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
// Shared with `build.rs` via `#[path = "src/schema_gate.rs"]`: the build script
// generates `specs/config.schema.expected.json` and this module decides whether
// the checked-in copy still matches. It lives in `src/` so it can be unit-tested
// (a build script cannot be).
pub mod schema_gate;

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
    /// Cross-layer conflicts recorded during resolution (currently: a
    /// database-repo layer value shadowing a differing in-tree repo value).
    /// This is the data path consumed by the UI and `ah config <key> --explain`
    /// to surface an out-of-tree override that is masking a committed value.
    pub conflicts: Vec<ConflictRecord>,
}

/// A recorded configuration conflict surfaced as a **warning** during
/// resolution (Configuration.md §"Conflict warnings (database repo vs in-tree
/// repo)").
///
/// The database repo layer ([`Scope::DbRepo`]) sits directly above the in-tree
/// repo scope ([`Scope::Repo`]); when both set the same dotted key to a
/// *different* value, the database value wins the ordinary merge (higher
/// precedence) but the disagreement is not silent — it is recorded here so an
/// operator can see that an out-of-tree override is shadowing a committed value.
#[derive(Clone, Debug, PartialEq)]
pub struct ConflictRecord {
    /// The dotted key path both layers set to different values.
    pub key: String,
    /// The winning value from the higher-precedence database layer.
    pub db_value: J,
    /// The shadowed value committed in the in-tree repo scope.
    pub in_tree_value: J,
    /// The scope that won (currently always [`Scope::DbRepo`]).
    pub winning_scope: Scope,
    /// The scope that was shadowed (currently always [`Scope::Repo`]).
    pub shadowed_scope: Scope,
    /// The owning database fragment name for the winning value, when known, so
    /// the warning can name the subsystem that introduced the override.
    pub fragment: Option<String>,
    /// Whether the winning key was pinned (non-overridable) by some layer, and
    /// by which scope — reported so `--explain` can show the pin outcome.
    pub pinned_by: Option<Scope>,
}

/// A pre-built configuration layer injected by a caller.
///
/// The engine stays **source-agnostic**: callers assemble a layer's JSON
/// document (for a database layer, the namespace-disjoint union of its named
/// fragments) outside config-core and hand it in tagged with the [`Scope`] it
/// occupies. This is how the database org/team, workspace, and repo layers reach
/// the merge without config-core taking on any database/IO dependency.
#[derive(Clone, Debug)]
pub struct InjectedLayer {
    /// The precedence position this layer occupies.
    pub scope: Scope,
    /// The already-assembled JSON document for this layer (may carry an
    /// `enforced` array of dotted keys to declare its non-overridable pins).
    pub json: J,
    /// Optional owning fragment name, threaded into provenance for
    /// database-sourced values so `ah config --explain` can report it.
    pub fragment: Option<String>,
}

impl InjectedLayer {
    /// Convenience constructor for a layer with no fragment label.
    pub fn new(scope: Scope, json: J) -> Self {
        Self {
            scope,
            json,
            fragment: None,
        }
    }

    /// Convenience constructor for a database layer carrying a fragment label.
    pub fn with_fragment(scope: Scope, json: J, fragment: impl Into<String>) -> Self {
        Self {
            scope,
            json,
            fragment: Some(fragment.into()),
        }
    }

    /// Constructor for a database fragment layer that also declares its
    /// non-overridable pins. The pins are embedded into the layer's JSON as the
    /// top-level `enforced` array — the same shape the file/System scopes use —
    /// so the universal foundation-upward masking in [`load_all_with_injected`]
    /// applies to database fragments with no special-casing. Existing `enforced`
    /// entries already in `json` are preserved and de-duplicated with `enforced`.
    ///
    /// This is a pure, IO-free helper so a caller (e.g. the database fragments
    /// store in `ah-local-db`) can turn one named fragment's `(document, pins)`
    /// into a mergeable layer without config-core taking on any database
    /// dependency.
    pub fn with_fragment_and_pins(
        scope: Scope,
        mut json: J,
        fragment: impl Into<String>,
        enforced: impl IntoIterator<Item = String>,
    ) -> Self {
        let mut pins: Vec<J> = Vec::new();
        let mut seen: std::collections::BTreeSet<String> = Default::default();
        // Preserve any pins already present on the document.
        if let Some(existing) = json.get("enforced").and_then(|v| v.as_array()) {
            for v in existing {
                if let Some(s) = v.as_str() {
                    if seen.insert(s.to_string()) {
                        pins.push(J::String(s.to_string()));
                    }
                }
            }
        }
        for key in enforced {
            if seen.insert(key.clone()) {
                pins.push(J::String(key));
            }
        }
        if !pins.is_empty() {
            if let Some(obj) = json.as_object_mut() {
                obj.insert("enforced".to_string(), J::Array(pins));
            }
        }
        Self {
            scope,
            json,
            fragment: Some(fragment.into()),
        }
    }
}

/// Load and merge all configuration layers according to precedence rules.
///
/// Precedence order (low → high):
/// system < user < repo < repo-user < env < cli-config < flags.
///
/// This is the file/env/CLI-only entry point, preserved for existing callers.
/// To also inject database layers, use [`load_all_with_injected`].
pub fn load_all(paths: &paths::Paths, cli_layer: Option<&J>) -> Result<Resolved> {
    load_all_with_injected(paths, cli_layer, &[])
}

/// Load and merge all configuration layers, including caller-injected layers.
///
/// `injected` layers are merged at their tagged [`Scope`] positions, exactly as
/// the CLI/env layers are, so a caller can add the database org/team, workspace,
/// and repo layers (or any other scope) without config-core knowing their
/// source. Full precedence lattice (low → high):
///
/// system < db-org/team < user < db-workspace < repo < db-repo < repo-user <
/// env < cli-config < flags.
///
/// **Generalized pins.** Any layer (file *or* injected) may declare an
/// `enforced` array of dotted keys. Masking is applied **foundation-upward**:
/// layers are processed lowest-precedence first, and once a key is pinned by a
/// layer it is masked out of every higher-precedence layer, so it cannot be
/// reintroduced. When two layers pin the same key, the more-foundational
/// (lower-precedence) pin wins.
pub fn load_all_with_injected(
    paths: &paths::Paths,
    cli_layer: Option<&J>,
    injected: &[InjectedLayer],
) -> Result<Resolved> {
    load_all_with_policy(paths, cli_layer, injected, FileLayerPolicy::IgnoreInvalid)
}

/// How callers handle unreadable or invalid file-backed configuration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileLayerPolicy {
    /// Preserve the historical best-effort CLI loading behavior.
    IgnoreInvalid,
    /// Reject invalid or unreadable layers, and a missing explicitly selected
    /// CLI config. Missing optional system/user/repository layers remain valid.
    /// Diagnostics name the layer/path, never its potentially secret contents.
    RejectInvalid,
}

fn load_file_layer(
    path: &std::path::Path,
    scope: Scope,
    policy: FileLayerPolicy,
) -> Result<Option<loader::Layer>> {
    if policy == FileLayerPolicy::IgnoreInvalid {
        return Ok(path.exists().then(|| loader::read_layer_from_file(path, scope).ok()).flatten());
    }
    let present = path.try_exists().map_err(|_| {
        anyhow::anyhow!(
            "cannot inspect {scope:?} configuration layer at {}",
            path.display()
        )
    })?;
    if !present {
        anyhow::ensure!(
            scope != Scope::CliConfig,
            "missing explicit {scope:?} configuration layer at {}",
            path.display()
        );
        return Ok(None);
    }
    // TOML/schema errors can quote the source value. Do not attach that error
    // chain to this pre-allocation validation diagnostic.
    loader::read_layer_from_file(path, scope).map(Some).map_err(|_| {
        anyhow::anyhow!(
            "unreadable or invalid {scope:?} configuration layer at {}",
            path.display()
        )
    })
}

/// Load the same layers and precedence as [`load_all_with_injected`], with an
/// explicit file-error policy. Resource preparation uses strict loading so an
/// invalid later scope cannot silently select a default service after an earlier
/// service has already been allocated. No alternative merger or discovery rules.
pub fn load_all_with_policy(
    paths: &paths::Paths,
    cli_layer: Option<&J>,
    injected: &[InjectedLayer],
    policy: FileLayerPolicy,
) -> Result<Resolved> {
    use Scope::*;

    let mut prov = provenance::Provenance::default();
    let mut json = serde_json::json!({});

    // Load file layers, keeping them alive for the merge process.
    let system_layer = load_file_layer(&paths.system, System, policy)?;
    let user_layer = load_file_layer(&paths.user, User, policy)?;
    let repo_layer = paths
        .repo
        .as_ref()
        .map(|p| load_file_layer(p, Repo, policy))
        .transpose()?
        .flatten();
    let repo_user_layer = paths
        .repo_user
        .as_ref()
        .map(|p| load_file_layer(p, RepoUser, policy))
        .transpose()?
        .flatten();
    let env_layer = env::env_overlay()?;
    let cli_config_layer = paths
        .cli_config
        .as_ref()
        .map(|p| load_file_layer(p, CliConfig, policy))
        .transpose()?
        .flatten();

    // Assemble every layer as (json, scope, fragment). File/env/CLI layers carry
    // no fragment; injected layers may. We then order them by scope (precedence)
    // so masking can be applied foundation-upward regardless of insertion order.
    let mut layers: Vec<(&J, Scope, Option<&str>)> = Vec::new();
    if let Some(l) = system_layer.as_ref() {
        layers.push((&l.json, System, None));
    }
    if let Some(l) = user_layer.as_ref() {
        layers.push((&l.json, User, None));
    }
    if let Some(l) = repo_layer.as_ref() {
        layers.push((&l.json, Repo, None));
    }
    if let Some(l) = repo_user_layer.as_ref() {
        layers.push((&l.json, RepoUser, None));
    }
    layers.push((&env_layer, Env, None));
    if let Some(l) = cli_config_layer.as_ref() {
        layers.push((&l.json, CliConfig, None));
    }
    if let Some(l) = cli_layer {
        layers.push((l, Flags, None));
    }
    for inj in injected {
        layers.push((&inj.json, inj.scope, inj.fragment.as_deref()));
    }

    // Stable sort by scope: `Ord` == precedence, so this yields foundation-first
    // order while preserving insertion order among same-scope layers.
    layers.sort_by_key(|(_, scope, _)| *scope);

    // Conflict detection (Configuration.md §"Conflict warnings"): capture the
    // leaf values of the in-tree repo scope and, per database-repo fragment, the
    // leaves it sets. After the merge, any key both set to a *different* value is
    // recorded as a shadowing conflict. Captured from the raw (pre-mask) layers
    // so a pinned key is still reported (with its pin outcome).
    let repo_leaves: std::collections::BTreeMap<String, J> = repo_layer
        .as_ref()
        .map(|l| {
            let mut out = Default::default();
            collect_leaves(&l.json, "", &mut out);
            out
        })
        .unwrap_or_default();
    // (db-repo leaf value, owning fragment) keyed by dotted path.
    let mut db_repo_leaves: std::collections::BTreeMap<String, (J, Option<String>)> =
        Default::default();
    for inj in injected {
        if inj.scope == DbRepo {
            let mut leaves = Default::default();
            collect_leaves(&inj.json, "", &mut leaves);
            for (k, v) in leaves {
                db_repo_leaves.entry(k).or_insert((v, inj.fragment.clone()));
            }
        }
    }

    // Foundation-upward masking: `pinned` maps a dotted key to the *first*
    // (lowest-precedence) scope that pinned it. A key present in `pinned` is
    // masked out of every layer processed after the pin was recorded.
    let mut pinned: std::collections::BTreeMap<String, Scope> = Default::default();

    for (layer, scope, fragment) in layers {
        // 1. Mask keys already pinned by more-foundational layers. Before
        //    removing each pinned key, capture any *differing* value this
        //    higher layer set for it: that override is being dropped by the
        //    foundational pin, and `--explain`/`--explain-security` surface it
        //    (requested vs effective). A value that merely agrees with the
        //    pinned value is not recorded (it is not a would-be override).
        let mut masked_layer = layer.clone();
        for key in pinned.keys() {
            if let Some(dropped_val) = leaf_at(layer, key) {
                if leaf_at(&json, key).as_ref() != Some(&dropped_val) {
                    prov.dropped.entry(key.clone()).or_default().push((scope, dropped_val));
                }
            }
            enforcement::remove_dotted(&mut masked_layer, key);
        }

        // 2. Merge and record provenance for what survived.
        merge::merge_two_json(&mut json, masked_layer.clone());
        record_layer_provenance(&masked_layer, scope, fragment, &mut prov, "");

        // 3. Register this layer's own pins. The lowest pinner wins, so only
        //    insert keys not already pinned by a foundation layer.
        let enforcement = enforcement_from_layer(layer);
        for key in enforcement.keys {
            prov.enforced.insert(key.clone());
            pinned.entry(key.clone()).or_insert(scope);
            prov.pinned_by.entry(key).or_insert(scope);
        }
    }

    // Emit a conflict record for every key the database-repo layer and the
    // in-tree repo scope both set to differing values. The database value wins
    // (it merged last of the two), so we report the shadowed in-tree value.
    let mut conflicts: Vec<ConflictRecord> = Vec::new();
    for (key, (db_value, fragment)) in &db_repo_leaves {
        // Skip the synthetic `enforced` pin array — it is not a config value.
        if key == "enforced" {
            continue;
        }
        if let Some(in_tree_value) = repo_leaves.get(key) {
            if in_tree_value != db_value {
                conflicts.push(ConflictRecord {
                    key: key.clone(),
                    db_value: db_value.clone(),
                    in_tree_value: in_tree_value.clone(),
                    winning_scope: DbRepo,
                    shadowed_scope: Repo,
                    fragment: fragment.clone(),
                    pinned_by: prov.pinned_by.get(key).copied(),
                });
            }
        }
    }

    Ok(Resolved {
        json,
        provenance: prov,
        conflicts,
    })
}

/// Fetch the **leaf** value at a dotted path, if it is set and is not an object
/// (arrays and scalars count as leaves; a nested object does not). Used to
/// detect a would-be override a foundational pin dropped.
fn leaf_at(v: &J, dotted: &str) -> Option<J> {
    let mut cur = v;
    for part in dotted.split('.') {
        cur = cur.get(part)?;
    }
    if cur.is_object() {
        None
    } else {
        Some(cur.clone())
    }
}

/// Collect all scalar/array **leaf** values of a JSON document into a flat map
/// keyed by dotted path. Objects recurse; arrays and scalars are leaves (arrays
/// merge wholesale, so they are compared as a unit). Used by conflict detection
/// to compare what two layers each set for the same key.
fn collect_leaves(v: &J, prefix: &str, out: &mut std::collections::BTreeMap<String, J>) {
    match v {
        J::Object(obj) => {
            for (k, val) in obj {
                let pfx = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                collect_leaves(val, &pfx, out);
            }
        }
        _ => {
            out.insert(prefix.to_string(), v.clone());
        }
    }
}

/// Record provenance for all values in a layer
fn record_layer_provenance(
    layer: &J,
    scope: Scope,
    fragment: Option<&str>,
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
                record_layer_provenance(v, scope, fragment, prov, &pfx);
            }
        }
        _ => {
            // Record scalar/null/array values (arrays merge wholesale).
            prov.winner.insert(prefix.to_string(), scope);
            prov.changes.entry(prefix.to_string()).or_default().push((scope, layer.clone()));
            // Track (or clear) the owning database fragment for this key so a
            // later file layer that overrides a DB value drops the fragment.
            match fragment {
                Some(name) => {
                    prov.fragment.insert(prefix.to_string(), name.to_string());
                }
                None => {
                    prov.fragment.remove(prefix);
                }
            }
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

    /// Verifies that [`FileLayerPolicy::RejectInvalid`] refuses every malformed or
    /// unreadable file-backed layer, that its diagnostics name only the scope and
    /// the path (never the file's — potentially secret — contents), that a missing
    /// *explicitly selected* CLI config is an error while missing optional layers
    /// are not, and that the legacy `IgnoreInvalid` behavior and CLI precedence are
    /// unchanged.
    #[test]
    fn test_strict_file_policy_rejects_invalid_layers_without_exposing_values() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut paths = paths::Paths {
            system: root.path().join("system.toml"),
            user: root.path().join("user.toml"),
            repo: Some(root.path().join("repo.toml")),
            repo_user: Some(root.path().join("repo-user.toml")),
            cli_config: None,
        };
        let flags = serde_json::json!({"ui": "tui"});
        let strict = |paths: &paths::Paths| {
            load_all_with_policy(paths, Some(&flags), &[], FileLayerPolicy::RejectInvalid)
        };
        assert_eq!(strict(&paths)?.json, load_all(&paths, Some(&flags))?.json);
        for (path, scope) in [
            (paths.system.clone(), Scope::System),
            (paths.user.clone(), Scope::User),
            (paths.repo.clone().unwrap(), Scope::Repo),
            (paths.repo_user.clone().unwrap(), Scope::RepoUser),
            (root.path().join("explicit.toml"), Scope::CliConfig),
        ] {
            if scope == Scope::CliConfig {
                paths.cli_config = Some(path.clone());
            }
            for invalid in [
                "secret-value = [malformed-private-token",
                "ui = 'private-invalid-token'",
            ] {
                std::fs::write(&path, invalid)?;
                let error = strict(&paths).expect_err("strict policy accepted invalid layer");
                let diagnostic = format!("{error:#}");
                assert!(
                    diagnostic.contains(&format!("{scope:?}"))
                        && diagnostic.contains(&path.display().to_string())
                );
                assert!(
                    !diagnostic.contains("private-token")
                        && !diagnostic.contains("private-invalid-token")
                );
                assert_eq!(
                    load_all(&paths, Some(&flags))?.json["ui"],
                    "tui",
                    "legacy ignore policy changed"
                );
            }
            std::fs::remove_file(&path)?;
            std::fs::create_dir(&path)?;
            assert!(strict(&paths).is_err(), "unreadable file layer was ignored");
            std::fs::remove_dir(&path)?;
            if scope == Scope::CliConfig {
                assert!(strict(&paths).unwrap_err().to_string().contains("missing explicit"));
            } else {
                strict(&paths)?;
            }
            std::fs::write(&path, "ui = 'webui'")?;
            let selected = strict(&paths)?;
            assert_eq!(
                selected.json["ui"], "tui",
                "strict policy changed CLI precedence"
            );
            assert_eq!(selected.json, load_all(&paths, Some(&flags))?.json);
            std::fs::remove_file(&path)?;
        }
        Ok(())
    }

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

    /// CFG3: injected org/team, workspace, and repo database layers merge at
    /// their CFG1 precedence positions end to end through
    /// [`load_all_with_injected`].
    ///
    /// Layer lattice (low → high):
    /// `System < DbOrg < DbTeam < User < DbWorkspace < Repo < DbRepo < RepoUser`.
    /// Each injected layer sets a distinct key plus a shared `contested` key, so
    /// the highest-precedence setter of `contested` (DbRepo here) must win, while
    /// each layer's exclusive key survives.
    #[test]
    fn test_injected_db_layers_merge_at_correct_scopes() {
        let temp_dir = TempDir::new().unwrap();

        // In-tree user + repo file layers.
        let user_config_path = temp_dir.path().join("user.toml");
        std::fs::write(
            &user_config_path,
            "user-only = \"from-user\"\ncontested = \"user\"\n",
        )
        .unwrap();
        let repo_config_path = temp_dir.path().join("repo.toml");
        std::fs::write(
            &repo_config_path,
            "repo-only = \"from-repo\"\ncontested = \"repo\"\n",
        )
        .unwrap();

        let paths = paths::Paths {
            system: temp_dir.path().join("system.toml"), // absent
            user: user_config_path,
            repo: Some(repo_config_path),
            repo_user: None,
            cli_config: None,
        };

        let injected = vec![
            InjectedLayer::with_fragment(
                DbOrg,
                serde_json::json!({ "org-only": "from-org", "contested": "db-org" }),
                "org",
            ),
            InjectedLayer::with_fragment(
                DbWorkspace,
                serde_json::json!({ "ws-only": "from-ws", "contested": "db-ws" }),
                "workspace",
            ),
            InjectedLayer::with_fragment(
                DbRepo,
                serde_json::json!({ "dbrepo-only": "from-dbrepo", "contested": "db-repo" }),
                "repo",
            ),
        ];

        let resolved = load_all_with_injected(&paths, None, &injected).unwrap();

        // Every layer's exclusive key survives.
        assert_eq!(resolved.json["org-only"], "from-org");
        assert_eq!(resolved.json["user-only"], "from-user");
        assert_eq!(resolved.json["ws-only"], "from-ws");
        assert_eq!(resolved.json["repo-only"], "from-repo");
        assert_eq!(resolved.json["dbrepo-only"], "from-dbrepo");

        // DbRepo is the highest-precedence setter of `contested`, so it wins.
        assert_eq!(resolved.json["contested"], "db-repo");
        assert_eq!(resolved.provenance.winner["contested"], DbRepo);

        // Provenance names the owning fragment for a database-sourced key.
        assert_eq!(resolved.provenance.winner["org-only"], DbOrg);
        assert_eq!(resolved.provenance.fragment["org-only"], "org");
        assert_eq!(resolved.provenance.winner["ws-only"], DbWorkspace);
        assert_eq!(resolved.provenance.fragment["dbrepo-only"], "repo");
    }

    /// CFG3: when the database repo layer and the in-tree repo scope set the
    /// same key to *different* values, the database value wins the merge and the
    /// disagreement is recorded as a conflict warning.
    #[test]
    fn test_db_repo_vs_in_tree_conflict_is_reported() {
        let temp_dir = TempDir::new().unwrap();
        let repo_config_path = temp_dir.path().join("repo.toml");
        std::fs::write(
            &repo_config_path,
            "ui = \"tui\"\n[repo]\ntask-runner = \"make\"\n",
        )
        .unwrap();

        let paths = paths::Paths {
            system: temp_dir.path().join("system.toml"),
            user: temp_dir.path().join("user.toml"),
            repo: Some(repo_config_path),
            repo_user: None,
            cli_config: None,
        };

        // DB repo layer overrides `repo.task-runner` to a different value and
        // also sets a key the in-tree repo does not (no conflict for that one).
        let injected = vec![InjectedLayer::with_fragment(
            DbRepo,
            serde_json::json!({ "repo": { "task-runner": "just", "extra": "db" } }),
            "repo",
        )];

        let resolved = load_all_with_injected(&paths, None, &injected).unwrap();

        // Database value wins the merge (higher precedence).
        assert_eq!(resolved.json["repo"]["task-runner"], "just");
        assert_eq!(resolved.provenance.winner["repo.task-runner"], DbRepo);

        // Exactly one conflict is reported for the contested key.
        assert_eq!(resolved.conflicts.len(), 1, "one conflict expected");
        let c = &resolved.conflicts[0];
        assert_eq!(c.key, "repo.task-runner");
        assert_eq!(c.db_value, "just");
        assert_eq!(c.in_tree_value, "make");
        assert_eq!(c.winning_scope, DbRepo);
        assert_eq!(c.shadowed_scope, Repo);
        assert_eq!(c.fragment.as_deref(), Some("repo"));
        assert_eq!(c.pinned_by, None);
    }

    /// A DB-repo value that *agrees* with the in-tree repo value is not a
    /// conflict; and a pinned DB-repo override reports its pin outcome.
    #[test]
    fn test_db_repo_conflict_pin_outcome_and_no_false_positive() {
        let temp_dir = TempDir::new().unwrap();
        let repo_config_path = temp_dir.path().join("repo.toml");
        std::fs::write(
            &repo_config_path,
            "[repo]\ntask-runner = \"make\"\nagreed = \"same\"\n",
        )
        .unwrap();
        let paths = paths::Paths {
            system: temp_dir.path().join("system.toml"),
            user: temp_dir.path().join("user.toml"),
            repo: Some(repo_config_path),
            repo_user: None,
            cli_config: None,
        };

        // Pin `repo.task-runner` from the DB repo layer; `repo.agreed` matches.
        let injected = vec![InjectedLayer::with_fragment_and_pins(
            DbRepo,
            serde_json::json!({ "repo": { "task-runner": "just", "agreed": "same" } }),
            "repo",
            ["repo.task-runner".to_string()],
        )];
        let resolved = load_all_with_injected(&paths, None, &injected).unwrap();

        // Only the differing key conflicts; the agreeing key does not.
        assert_eq!(resolved.conflicts.len(), 1);
        let c = &resolved.conflicts[0];
        assert_eq!(c.key, "repo.task-runner");
        assert_eq!(c.pinned_by, Some(DbRepo));
        assert!(resolved.provenance.enforced.contains("repo.task-runner"));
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
