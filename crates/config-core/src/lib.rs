// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Generic configuration engine with schema validation, merging, and provenance tracking.
//!
//! This crate provides the core functionality for loading, validating, merging, and
//! extracting configuration from various sources (files, environment variables, CLI flags).
//! All operations work on serde_json::Value for field-agnostic processing.

pub mod enforcement;
pub mod env;
pub mod extract;
pub mod loader;
pub mod merge;
pub mod paths;
pub mod provenance;
pub mod schema;

pub use provenance::{Scope, Scope::*};
pub use schema::SchemaRoot;

use anyhow::Result;
use serde_json::Value as J;

/// Final resolved configuration with provenance information
#[derive(Debug)]
pub struct Resolved {
    /// Final merged JSON configuration
    pub json: J,
    /// Provenance tracking for all configuration values
    pub provenance: provenance::Provenance,
}

/// Load and merge all configuration layers according to precedence rules
///
/// Precedence order: system < user < repo < repo-user < env < cli-config < flags
pub fn load_all(paths: &paths::Paths, cli_layer: Option<&J>) -> Result<Resolved> {
    use Scope::*;

    let mut prov = provenance::Provenance::default();
    let mut json = serde_json::json!({});

    // Load system layer (may contain enforcement rules)
    let system_layer = if paths.system.exists() {
        Some(loader::read_layer_from_file(&paths.system, System)?)
    } else {
        None
    };

    // Extract enforcement rules from system layer
    let enforcement = if let Some(ref layer) = system_layer {
        enforcement_from_layer(&layer.json)
    } else {
        enforcement::Enforcement::default()
    };

    // Load all layers, keeping them alive for the merge process
    let user_layer = paths
        .user
        .exists()
        .then(|| loader::read_layer_from_file(&paths.user, User).ok())
        .flatten();
    let repo_layer = paths
        .repo
        .as_ref()
        .and_then(|p| p.exists().then(|| loader::read_layer_from_file(p, Repo).ok()))
        .flatten();
    let repo_user_layer = paths
        .repo_user
        .as_ref()
        .and_then(|p| p.exists().then(|| loader::read_layer_from_file(p, RepoUser).ok()))
        .flatten();
    let env_layer = env::env_overlay()?;
    let cli_config_layer = paths
        .cli_config
        .as_ref()
        .and_then(|p| p.exists().then(|| loader::read_layer_from_file(p, CliConfig).ok()))
        .flatten();

    // Define layers in precedence order
    let layers = vec![
        (system_layer.as_ref().map(|l| &l.json), System),
        (user_layer.as_ref().map(|l| &l.json), User),
        (repo_layer.as_ref().map(|l| &l.json), Repo),
        (repo_user_layer.as_ref().map(|l| &l.json), RepoUser),
        (Some(&env_layer), Env),
        (cli_config_layer.as_ref().map(|l| &l.json), CliConfig),
        (cli_layer, Flags),
    ];

    // Merge layers in precedence order
    for (layer_opt, scope) in layers {
        if let Some(layer) = layer_opt {
            let mut masked_layer = layer.clone();

            // Mask enforced keys for non-system scopes
            if scope != System {
                enforcement::mask_layer(&mut masked_layer, &enforcement);
            }

            merge::merge_two_json(&mut json, masked_layer.clone());
            // Record provenance for the actual values that were set
            record_layer_provenance(&masked_layer, scope, &mut prov, "");
        }
    }

    // Mark enforced keys in provenance
    prov.enforced.extend(enforcement.keys);

    Ok(Resolved {
        json,
        provenance: prov,
    })
}

/// Record provenance for all values in a layer
fn record_layer_provenance(
    layer: &J,
    scope: Scope,
    prov: &mut provenance::Provenance,
    prefix: &str,
) {
    use serde_json::Value::*;
    match layer {
        Object(obj) => {
            for (k, v) in obj {
                let pfx = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{}.{}", prefix, k)
                };
                record_layer_provenance(v, scope, prov, &pfx);
            }
        }
        Array(_) => {
            // Record the entire array
            prov.winner.insert(prefix.to_string(), scope);
            prov.changes.entry(prefix.to_string()).or_default().push((scope, layer.clone()));
        }
        _ => {
            // Record scalar/null values
            prov.winner.insert(prefix.to_string(), scope);
            prov.changes.entry(prefix.to_string()).or_default().push((scope, layer.clone()));
        }
    }
}

/// Extract enforcement rules from system layer
fn enforcement_from_layer(system_json: &J) -> enforcement::Enforcement {
    let mut set = std::collections::BTreeSet::new();
    if let Some(arr) = system_json.get("enforced").and_then(|v| v.as_array()) {
        for v in arr {
            if let Some(s) = v.as_str() {
                set.insert(s.to_string());
            }
        }
    }
    enforcement::Enforcement { keys: set }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Verifies that TOML configuration files are correctly parsed into JSON,
    /// including nested tables and their key-value pairs.
    #[test]
    fn test_toml_parsing() {
        let toml = r#"
            ui = "tui"
            [repo]
            task-runner = "just"
        "#;

        let json = loader::parse_toml_to_json(toml).unwrap();
        assert_eq!(json["ui"], "tui");
        assert_eq!(json["repo"]["task-runner"], "just");
    }

    /// Verifies that valid configuration values pass schema validation.
    #[test]
    fn test_schema_validation() {
        let valid_toml = r#"
            ui = "tui"
            [repo]
            supported-agents = "all"
            [repo.init]
            task-runner = "just"
        "#;

        let json = loader::parse_toml_to_json(valid_toml).unwrap();
        assert!(loader::validate_against_schema(&json).is_ok());
    }

    /// Verifies that invalid configuration values (e.g., unrecognized enum variants) fail schema validation.
    #[test]
    fn test_invalid_schema_validation() {
        let invalid_toml = r#"
            ui = "invalid-ui-value"
        "#;

        let json = loader::parse_toml_to_json(invalid_toml).unwrap();
        assert!(loader::validate_against_schema(&json).is_err());
    }

    /// Verifies that nested objects are merged recursively, preserving existing keys
    /// while adding new ones from the overlay layer.
    #[test]
    fn test_merge_deep_objects() {
        let mut base = serde_json::json!({"a": {"b": 1}});
        let layer = serde_json::json!({"a": {"c": 2}});

        merge::merge_two_json(&mut base, layer);
        assert_eq!(base["a"]["b"], 1);
        assert_eq!(base["a"]["c"], 2);
    }

    /// Verifies that arrays are replaced entirely during merge rather than being combined.
    #[test]
    fn test_merge_arrays_replace() {
        let mut base = serde_json::json!({"arr": [1, 2]});
        let layer = serde_json::json!({"arr": [3, 4]});

        merge::merge_two_json(&mut base, layer);
        assert_eq!(base["arr"], serde_json::json!([3, 4]));
    }

    /// Verifies that dotted key paths (e.g., "repo.task-runner") are correctly expanded
    /// into nested JSON objects.
    #[test]
    fn test_insert_dotted() {
        let mut root = serde_json::json!({});
        merge::insert_dotted(&mut root, "repo.task-runner", serde_json::json!("just"));
        assert_eq!(root["repo"]["task-runner"], "just");
    }

    /// Verifies that enforced keys from the system layer are removed from user-provided
    /// configuration layers, preventing users from overriding system-enforced settings.
    #[test]
    fn test_enforcement_masking() {
        let mut layer = serde_json::json!({"remote-server": "user-value", "ui": "tui"});
        let enforcement = enforcement::Enforcement {
            keys: ["remote-server".to_string()].into(),
        };

        enforcement::mask_layer(&mut layer, &enforcement);
        assert!(!layer.as_object().unwrap().contains_key("remote-server"));
        assert_eq!(layer["ui"], "tui");
    }

    /// Verifies that provenance tracking correctly records which configuration scope
    /// (e.g., User, Repo) provided the winning value for each key.
    #[test]
    fn test_provenance_tracking() {
        let before = serde_json::json!({"key": "old"});
        let after = serde_json::json!({"key": "new"});

        let mut prov = provenance::Provenance::default();
        provenance::record_diff(&before, &after, Scope::User, &mut prov, "");

        assert_eq!(prov.winner["key"], Scope::User);
        assert_eq!(
            prov.changes["key"][0],
            (Scope::User, serde_json::json!("new"))
        );
    }

    /// Verifies that configuration file paths are correctly discovered for system, user,
    /// repo, and repo-user scopes based on a given repository root.
    #[test]
    fn test_paths_discovery() {
        let temp_dir = TempDir::new().unwrap();
        let repo_root = temp_dir.path().join("repo");
        std::fs::create_dir(&repo_root).unwrap();

        let paths = paths::discover_paths(Some(&repo_root));

        assert!(paths.system.to_string_lossy().contains("agent-harbor"));
        assert_eq!(paths.user.file_name().unwrap(), "config.toml");
        if let Ok(ah_home) = std::env::var("AH_HOME") {
            assert_eq!(
                paths.user,
                std::path::Path::new(&ah_home).join("config.toml")
            );
        } else {
            assert_eq!(
                paths.user.parent().unwrap().file_name().unwrap(),
                "agent-harbor"
            );
        }
        assert!(paths.repo.unwrap().starts_with(&repo_root));
        assert!(paths.repo_user.unwrap().starts_with(&repo_root));
    }

    /// Verifies that environment variables with the AH_ prefix are correctly parsed
    /// and converted into a configuration overlay with non-empty keys.
    #[test]
    fn test_env_overlay() {
        // Test that env overlay handles AH_ prefix correctly
        let original_socket = std::env::var_os("AH_FS_SNAPSHOTS_DAEMON_SOCKET");
        std::env::remove_var("AH_FS_SNAPSHOTS_DAEMON_SOCKET");
        let overlay = env::env_overlay().unwrap();
        // Should only contain flattened AH_* entries; allow running under env noise
        let map = overlay.as_object().unwrap();
        for (k, _v) in map {
            assert!(
                !k.is_empty(),
                "Environment overlay keys should be non-empty (got '{}')",
                k
            );
        }
        if let Some(value) = original_socket {
            std::env::set_var("AH_FS_SNAPSHOTS_DAEMON_SOCKET", value);
        }
    }

    /// Verifies that CLI flag key-value pairs are correctly converted into a nested
    /// JSON configuration overlay with proper dotted-path expansion.
    #[test]
    fn test_flags_overlay() {
        let flags = vec![("repo.task-runner", "just"), ("ui", "tui")];
        let overlay = env::flags_overlay(&flags);

        assert_eq!(overlay["repo"]["task-runner"], "just");
        assert_eq!(overlay["ui"], "tui");
    }

    /// Verifies that typed configuration structs can be correctly extracted from
    /// merged JSON configuration using both root-level and path-based extraction.
    #[test]
    fn test_typed_extraction() {
        let json = serde_json::json!({
            "ui": "tui",
            "tui-font-style": "nerdfont",
            "repo": {
                "supported-agents": "all",
                "init": {
                    "task-runner": "just"
                }
            }
        });

        // UI fields are now flattened at root level
        let ui_root: ah_config_types::ui::UiRoot = extract::get(&json).unwrap();
        assert_eq!(ui_root.ui, Some(ah_config_types::ui::Ui::Tui));
        assert_eq!(ui_root.tui_font_style, Some("nerdfont".to_string()));

        let repo_config: ah_config_types::repo::RepoConfig =
            extract::get_at(&json, "repo").unwrap();
        assert_eq!(
            repo_config.supported_agents,
            Some(ah_config_types::repo::SupportedAgents::All)
        );
        assert_eq!(repo_config.init.task_runner, Some("just".to_string()));
    }

    // -- flatten_general_section tests -----------------------------------------

    /// Keys inside `[general]` are hoisted to the root level so the config
    /// system can see them (it expects flat root-level keys).
    #[test]
    fn test_flatten_general_section_hoists_keys() {
        let mut json = serde_json::json!({
            "general": {
                "multiplexer": "zellij",
                "agents": ["codex"]
            }
        });

        loader::flatten_general_section(&mut json);

        assert_eq!(json["multiplexer"], "zellij");
        assert_eq!(json["agents"], serde_json::json!(["codex"]));
        // `general` key itself must be removed.
        assert!(
            json.get("general").is_none(),
            "general section should be removed"
        );
    }

    /// Root-level keys take precedence when the same key also exists
    /// under `[general]`.
    #[test]
    fn test_flatten_general_section_root_takes_precedence() {
        let mut json = serde_json::json!({
            "multiplexer": "tmux",
            "general": {
                "multiplexer": "zellij",
                "editor": "vim"
            }
        });

        loader::flatten_general_section(&mut json);

        // Root-level "tmux" must win over [general] "zellij".
        assert_eq!(json["multiplexer"], "tmux");
        // "editor" only existed in [general] → hoisted.
        assert_eq!(json["editor"], "vim");
        assert!(json.get("general").is_none());
    }

    /// No-op when `[general]` is absent.
    #[test]
    fn test_flatten_general_section_noop_without_general() {
        let mut json = serde_json::json!({
            "multiplexer": "tmux",
            "ui": "tui"
        });

        let before = json.clone();
        loader::flatten_general_section(&mut json);
        assert_eq!(
            json, before,
            "should not modify JSON when [general] is absent"
        );
    }

    /// If `general` is not a table (e.g. a string), it is left in place so
    /// the schema validator can report the problem.
    #[test]
    fn test_flatten_general_section_non_table_preserved() {
        let mut json = serde_json::json!({
            "general": "not-a-table"
        });

        loader::flatten_general_section(&mut json);

        // Non-table value should be put back for schema validation to reject.
        assert_eq!(json["general"], "not-a-table");
    }

    /// Integration: a TOML config written by the onboarding wizard (with
    /// `[general]`) is loaded and its keys become root-level after flattening.
    #[test]
    fn test_flatten_general_section_with_real_toml() {
        let toml = r#"
            ui = "tui"

            [general]
            multiplexer = "zellij"
            agents = ["codex", "claude-code"]
        "#;

        let mut json = loader::parse_toml_to_json(toml).unwrap();
        loader::flatten_general_section(&mut json);

        assert_eq!(json["ui"], "tui");
        assert_eq!(json["multiplexer"], "zellij");
        assert_eq!(json["agents"], serde_json::json!(["codex", "claude-code"]));
        assert!(json.get("general").is_none());
    }

    /// Integration: a config with `[general].multiplexer` is correctly loaded
    /// through the full `load_all` pipeline.
    #[test]
    fn test_load_all_with_general_section() {
        let temp_dir = TempDir::new().unwrap();

        // User config written by `ah onboard` style.
        let user_config_path = temp_dir.path().join("user_config.toml");
        std::fs::write(
            &user_config_path,
            r#"
ui = "tui"

[general]
multiplexer = "zellij"
"#,
        )
        .unwrap();

        let paths = paths::Paths {
            system: temp_dir.path().join("system_config.toml"),
            user: user_config_path,
            repo: None,
            repo_user: None,
            cli_config: None,
        };

        let resolved = load_all(&paths, None).unwrap();

        assert_eq!(resolved.json["ui"], "tui");
        assert_eq!(
            resolved.json["multiplexer"], "zellij",
            "[general].multiplexer should be hoisted to root"
        );
        assert!(
            resolved.json.get("general").is_none(),
            "general section should have been flattened away"
        );
    }

    /// Verifies the complete configuration loading pipeline: merging multiple layers
    /// (user, repo) with correct precedence and tracking provenance for each value.
    #[test]
    fn test_load_all_integration() {
        let temp_dir = TempDir::new().unwrap();
        let repo_root = temp_dir.path().join("repo");
        std::fs::create_dir(&repo_root).unwrap();

        // Create a temporary user config file
        let user_config_path = temp_dir.path().join("user_config.toml");
        std::fs::write(
            &user_config_path,
            r#"
            ui = "tui"
            [repo]
            supported-agents = "all"
        "#,
        )
        .unwrap();

        // Create a repo config file
        let repo_config_path = repo_root.join(".agents").join("config.toml");
        std::fs::create_dir_all(repo_config_path.parent().unwrap()).unwrap();
        std::fs::write(
            &repo_config_path,
            r#"
            [repo.init]
            task-runner = "just"
        "#,
        )
        .unwrap();

        // Create paths manually for testing
        let paths = paths::Paths {
            system: temp_dir.path().join("system_config.toml"), // doesn't exist
            user: user_config_path,
            repo: Some(repo_config_path),
            repo_user: None,
            cli_config: None,
        };

        let resolved = load_all(&paths, None).unwrap();

        // Check that values were merged correctly
        assert_eq!(resolved.json["ui"], "tui"); // UI field is now flattened to root
        assert_eq!(resolved.json["repo"]["supported-agents"], "all");
        assert_eq!(resolved.json["repo"]["init"]["task-runner"], "just");

        // Check provenance
        assert_eq!(resolved.provenance.winner.get("ui"), Some(&Scope::User));
        assert_eq!(
            resolved.provenance.winner.get("repo.supported-agents"),
            Some(&Scope::User)
        );
        assert_eq!(
            resolved.provenance.winner.get("repo.init.task-runner"),
            Some(&Scope::Repo)
        );
    }

    /// Verifies that the experimental Plugin Framework gate is off unless a
    /// config layer explicitly opts in, and that opting in flows through the
    /// full load pipeline and typed extraction.
    #[test]
    fn test_experimental_plugins_flag_pipeline() {
        // 1. Absent ⇒ the typed section is None and the gate reads disabled.
        let empty = serde_json::json!({});
        let section: Option<ah_config_types::experimental::ExperimentalConfig> =
            extract::get_at(&empty, "experimental").ok();
        assert!(section.is_none(), "no experimental section when unset");
        // The empty-config schema validates (the new section is optional).
        assert!(loader::validate_against_schema(&empty).is_ok());

        // 2. Explicit opt-in flows through the full load_all pipeline.
        let temp_dir = TempDir::new().unwrap();
        let user_config_path = temp_dir.path().join("user_config.toml");
        std::fs::write(
            &user_config_path,
            r#"
[experimental]
plugins = true
"#,
        )
        .unwrap();

        let paths = paths::Paths {
            system: temp_dir.path().join("system_config.toml"),
            user: user_config_path,
            repo: None,
            repo_user: None,
            cli_config: None,
        };

        let resolved = load_all(&paths, None).unwrap();
        assert_eq!(resolved.json["experimental"]["plugins"], true);
        // Extract just the experimental subsection (the full root can carry
        // deprecated env-only keys from the ambient shell, which is unrelated).
        let section: ah_config_types::experimental::ExperimentalConfig =
            extract::get_at(&resolved.json, "experimental").unwrap();
        assert!(
            section.plugins_enabled(),
            "experimental.plugins should be enabled after opt-in"
        );

        // 3. The opt-in config validates against the generated schema too.
        let optin = serde_json::json!({ "experimental": { "plugins": true } });
        assert!(loader::validate_against_schema(&optin).is_ok());
    }

    /// Verifies that [[llm-provider]] preset blocks are correctly parsed and validated.
    #[test]
    fn test_llm_provider_presets_parsing() {
        let toml_config = r#"
            [[llm-provider]]
            name = "openrouter"
            base-url = "https://openrouter.ai/api/v1"
            api-key-file = "~/.config/agent-harbor/keys/openrouter.key"
            api-style = "openai"

            [[llm-provider]]
            name = "local-ollama"
            base-url = "http://localhost:11434/v1"

            [[llm-provider]]
            name = "custom-anthropic"
            base-url = "https://api.anthropic.com"
            api-key-env = "ANTHROPIC_API_KEY"
            api-style = "anthropic"
            model = "claude-3-opus"
        "#;

        let json = loader::parse_toml_to_json(toml_config).unwrap();
        assert!(loader::validate_against_schema(&json).is_ok());

        // Verify the array of llm-provider presets is correctly parsed
        let presets = json["llm-provider"].as_array().unwrap();
        assert_eq!(presets.len(), 3);

        // Check first preset
        assert_eq!(presets[0]["name"], "openrouter");
        assert_eq!(presets[0]["base-url"], "https://openrouter.ai/api/v1");
        assert_eq!(
            presets[0]["api-key-file"],
            "~/.config/agent-harbor/keys/openrouter.key"
        );
        assert_eq!(presets[0]["api-style"], "openai");

        // Check second preset (minimal config)
        assert_eq!(presets[1]["name"], "local-ollama");
        assert_eq!(presets[1]["base-url"], "http://localhost:11434/v1");

        // Check third preset
        assert_eq!(presets[2]["name"], "custom-anthropic");
        assert_eq!(presets[2]["api-key-env"], "ANTHROPIC_API_KEY");
        assert_eq!(presets[2]["api-style"], "anthropic");
        assert_eq!(presets[2]["model"], "claude-3-opus");
    }

    /// Verifies that LLM provider presets can be extracted into typed structs.
    #[test]
    fn test_llm_provider_typed_extraction() {
        let json = serde_json::json!({
            "llm-provider": [
                {
                    "name": "test-preset",
                    "base-url": "https://api.example.com/v1",
                    "api-key-file": "~/.config/keys/test.key",
                    "api-style": "openai"
                },
                {
                    "name": "local",
                    "base-url": "http://localhost:8000/v1"
                }
            ]
        });

        let schema_root: schema::SchemaRoot = extract::get(&json).unwrap();
        assert_eq!(schema_root.llm_provider.len(), 2);

        let preset1 = &schema_root.llm_provider[0];
        assert_eq!(preset1.name, "test-preset");
        assert_eq!(preset1.base_url, "https://api.example.com/v1");
        assert_eq!(
            preset1.api_key_file,
            Some(std::path::PathBuf::from("~/.config/keys/test.key"))
        );
        assert_eq!(preset1.api_style, "openai");

        let preset2 = &schema_root.llm_provider[1];
        assert_eq!(preset2.name, "local");
        assert_eq!(preset2.base_url, "http://localhost:8000/v1");
        assert!(preset2.api_key_file.is_none());
        assert_eq!(preset2.api_style, "openai"); // default value
    }
}
