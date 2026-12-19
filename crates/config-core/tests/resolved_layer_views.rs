// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a resolution hands the consumers that merge a section across layers by
//! their own rules: `Resolved::layer_views` (every layer, lowest precedence
//! first, tagged with its scope, its loaded tier and its file or database
//! fragment) and `Resolved::agent_config` (the `[agent-config]` section resolved
//! over those views, never read from the generic deep merge of
//! `Resolved::json`). Both doc comments are the contract, with
//! `specs/Configuration.md` §"Configuration Layers and Precedence",
//! §"Database Configuration Source" and §"`[agent-config]` Section".
//!
//! No mocks: real files in a temporary directory and injected layers, through
//! the production loader.

mod support;

use std::path::{Path, PathBuf};

use ah_config_types::agent_config::{Effort, LayerRef, NoConsent, Sourced};
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
use config_core::paths::Paths;
use config_core::{InjectedLayer, Scope, load_all, load_all_with_injected};
use serde_json::{Value, json};
use support::logged;

/// Write `contents` to `relative` under `root`, creating its directory.
fn write(root: &Path, relative: &str, contents: &str) -> Result<PathBuf, String> {
    let path = root.join(relative);
    let parent = path.parent().ok_or("a layer file has a parent directory")?;
    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    std::fs::write(&path, contents).map_err(|error| error.to_string())?;
    Ok(path)
}

/// The label `ah-extensions` gives the built-in defaults layer it injects.
const BUILT_IN_LABEL: &str = "built-in Extension defaults";

/// Each layer view names where its layer came from: the file it was read
/// from, the database fragment that owns it, the built-in defaults' own label
/// (never presented as a database fragment), or nothing for a layer with no
/// source, in precedence order and with the layer's own document.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#database-configuration-source
#[test]
fn each_layer_view_names_the_file_fragment_or_label_it_came_from() {
    logged(
        "each_layer_view_names_the_file_fragment_or_label_it_came_from",
        |log| {
            let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
            let user = write(dir.path(), "user.toml", "editor = \"user-editor\"\n")?;
            let paths = Paths {
                system: dir.path().join("absent-system.toml"),
                user: user.clone(),
                repo: None,
                repo_user: None,
                cli_config: None,
            };
            let injected = [
                // The built-in defaults, injected the way `ah-extensions` does:
                // a fragment field that is a label, not a database fragment.
                InjectedLayer::with_fragment(
                    Scope::BuiltIn,
                    json!({ "editor": "built-in-editor" }),
                    BUILT_IN_LABEL,
                ),
                // A database layer assembled from its `org` fragment.
                InjectedLayer::with_fragment(
                    Scope::DbOrg,
                    json!({ "editor": "org-editor" }),
                    "org",
                ),
                // An injected layer whose caller named no fragment.
                InjectedLayer::new(Scope::DbWorkspace, json!({ "editor": "workspace-editor" })),
            ];
            let flags = json!({ "editor": "flag-editor" });
            let resolved = load_all_with_injected(&paths, Some(&flags), &injected)
                .map_err(|error| format!("the layers did not resolve: {error:#}"))?;
            let views = resolved.layer_views();
            let seen: Vec<(String, ConfigScopeTier, Option<String>)> = views
                .iter()
                .map(|view| (view.scope.tag.clone(), view.scope.tier, view.origin.clone()))
                .collect();
            log.line(format!("views: {seen:?}"));

            // Lowest precedence first; the environment layer is always present
            // (empty or not) and, like the flags, has no file or fragment.
            ensure_eq!(
                log,
                seen,
                vec![
                    (
                        "built-in".to_string(),
                        ConfigScopeTier::Configured,
                        Some(BUILT_IN_LABEL.to_string())
                    ),
                    (
                        "db-org".to_string(),
                        ConfigScopeTier::Configured,
                        Some("database fragment org".to_string())
                    ),
                    (
                        "user".to_string(),
                        ConfigScopeTier::Configured,
                        Some(user.display().to_string())
                    ),
                    (
                        "db-workspace".to_string(),
                        ConfigScopeTier::Configured,
                        None
                    ),
                    (
                        "environment".to_string(),
                        ConfigScopeTier::InvokingUser,
                        None
                    ),
                    (
                        "command-line".to_string(),
                        ConfigScopeTier::InvokingUser,
                        None
                    ),
                ],
                "each view's scope, tier and origin"
            );

            // Each view carries its own layer's document, not the merged one.
            let documents: Vec<(String, Value)> = views
                .iter()
                .filter(|view| view.scope.tag != "environment")
                .map(|view| (view.scope.tag.clone(), view.document.clone()))
                .collect();
            ensure_eq!(
                log,
                documents,
                vec![
                    (
                        "built-in".to_string(),
                        json!({ "editor": "built-in-editor" })
                    ),
                    ("db-org".to_string(), json!({ "editor": "org-editor" })),
                    ("user".to_string(), json!({ "editor": "user-editor" })),
                    (
                        "db-workspace".to_string(),
                        json!({ "editor": "workspace-editor" })
                    ),
                    (
                        "command-line".to_string(),
                        json!({ "editor": "flag-editor" })
                    ),
                ],
                "each view's document"
            );
            Ok(())
        },
    );
}

/// The user file of the `[agent-config]` test: an `effort` and a complete
/// `review` command definition with named arguments.
const USER_AGENT_CONFIG: &str = r#"
[agent-config]
effort = "high"

[agent-config.commands.review]
description = "Review a file for correctness bugs"
arguments = ["file", "focus"]
argument-hint = "<file> [focus]"
prompt = "Review $file for correctness bugs. Focus on: $focus."
"#;

/// The repository file of the `[agent-config]` test: its own `review`
/// definition, which sets neither `arguments` nor `argument-hint`.
const REPO_AGENT_CONFIG: &str = r#"
[agent-config.commands.review]
description = "Review the change against the repository checklist"
prompt = "Review the change against the repository checklist."
"#;

/// `Resolved::agent_config` resolves `[agent-config]` over the layers by the
/// section's own merge: a higher layer's definition of a named item replaces
/// the lower one whole, and every value names the layer and file it came from.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#agent-config-section
#[test]
fn agent_config_replaces_a_named_item_whole_and_names_its_layer() {
    logged(
        "agent_config_replaces_a_named_item_whole_and_names_its_layer",
        |log| {
            let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
            let user = write(dir.path(), "user.toml", USER_AGENT_CONFIG)?;
            let repo = write(dir.path(), "repo/.agents/config.toml", REPO_AGENT_CONFIG)?;
            let paths = Paths {
                system: dir.path().join("absent-system.toml"),
                user: user.clone(),
                repo: Some(repo.clone()),
                repo_user: None,
                cli_config: None,
            };
            let resolved =
                load_all(&paths, None).map_err(|error| format!("did not resolve: {error:#}"))?;
            ensure!(
                log,
                resolved.layer_errors.is_empty(),
                "both layers load: {:?}",
                resolved.layer_errors
            );
            let config = resolved.agent_config(SessionPolicy::UNRESTRICTED, &NoConsent);
            log.line(format!(
                "effort {:?}\ncommands {:?}\nfaults {:?}",
                config.effort, config.commands, config.faults
            ));
            ensure!(
                log,
                config.faults.is_empty(),
                "no layer's section is at fault: {:?}",
                config.faults
            );

            let user_layer = LayerRef {
                scope: ScopeRef::new("user", ConfigScopeTier::Configured),
                origin: Some(user.display().to_string()),
            };
            let repo_layer = LayerRef {
                scope: ScopeRef::new("repo", ConfigScopeTier::Untrusted),
                origin: Some(repo.display().to_string()),
            };

            // A value only the user file sets is in effect, sourced to it.
            ensure_eq!(
                log,
                config.effort.clone(),
                Some(Sourced {
                    value: Effort::High,
                    layer: user_layer.clone(),
                }),
                "agent-config.effort"
            );

            // The repository's definition of `review` is in effect as it wrote
            // it: the user's `arguments` and `argument-hint` are not grafted on.
            let review = config.commands.get("review").ok_or("no `review` command is in effect")?;
            ensure_eq!(
                log,
                review.entry.description.as_deref(),
                Some("Review the change against the repository checklist"),
                "the repository's definition is in effect"
            );
            ensure_eq!(
                log,
                review.entry.arguments.clone(),
                None,
                "the lower definition's `arguments` were replaced with it"
            );
            ensure_eq!(
                log,
                review.entry.argument_hint.clone(),
                None,
                "the lower definition's `argument-hint` was replaced with it"
            );
            ensure_eq!(
                log,
                review.defined_by.clone(),
                repo_layer,
                "the defining layer"
            );
            ensure_eq!(
                log,
                review.replaced.clone(),
                vec![user_layer],
                "the replaced lower definitions"
            );

            // The generic deep merge of the same layers does graft them, which
            // is why the section is never read from `Resolved::json`.
            ensure_eq!(
                log,
                resolved.json.pointer("/agent-config/commands/review/arguments"),
                Some(&json!(["file", "focus"])),
                "the deep-merged document keeps the user's arguments"
            );
            Ok(())
        },
    );
}
