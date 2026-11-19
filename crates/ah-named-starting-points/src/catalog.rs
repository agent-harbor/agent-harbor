// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The named starting points one workspace's configuration defines
//! (`specs/Named-Starting-Points.md` § "Definition" → "Where definitions are
//! read").
//!
//! Definitions are read from two layers only, the workspace file and the DB
//! workspace layer. A definition is taken **whole** from the highest-precedence
//! of them that defines its name: its fields are never merged across layers,
//! because a definition decides what is built and a partial override would
//! build something no layer states. A `[starting-points]` table in any other
//! layer is reported (a [`CatalogDiagnostic`]) and ignored.

use std::collections::{BTreeMap, BTreeSet};

use ah_config_types::policy_floor::ConfigScopeTier;
use ah_config_types::sandbox_profiles::EffectiveConfig;
use ah_config_types::starting_point_definitions::STARTING_POINTS_KEY;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::definition::{DefinitionRefusal, StartingPointDefinition, parse_definition};

/// The scope tag of the workspace file layer (`config_core::Scope::WorkspaceFile`).
pub const WORKSPACE_FILE_SCOPE: &str = "workspace-file";
/// The scope tag of the DB workspace layer (`config_core::Scope::DbWorkspace`).
pub const DB_WORKSPACE_SCOPE: &str = "db-workspace";

/// Where a definition came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefinitionOrigin {
    /// The layer's scope tag (`workspace-file` or `db-workspace`).
    pub scope: String,
    /// The file path or database fragment, when known.
    pub source: Option<String>,
    /// Whether the layer is trusted to have its recipe run: any tier but
    /// `Untrusted` (`config_core`'s in-tree workspace file before it is proven
    /// to be the enrolled revision). Preparation runs a recipe only from a
    /// trusted definition (`specs/Named-Starting-Points.md` § "Preparation").
    /// Absent in a serialized origin means untrusted.
    #[serde(default)]
    pub trusted: bool,
}

/// One named definition of the catalog: valid, or refused with reasons.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogEntry {
    /// The name.
    pub name: String,
    /// The layer it was taken from.
    pub origin: DefinitionOrigin,
    /// The table as written.
    pub table: Value,
    /// The validated definition, or `None` when refused.
    pub definition: Option<StartingPointDefinition>,
    /// Why it was refused (empty when valid).
    pub refusals: Vec<DefinitionRefusal>,
}

/// Something about the catalog's layers that is not one definition's fault.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogDiagnostic {
    /// The layer's scope tag.
    pub scope: String,
    /// The file path or database fragment, when known.
    pub source: Option<String>,
    /// The message.
    pub message: String,
}

/// The definitions of one workspace.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefinitionCatalog {
    /// By name.
    pub entries: BTreeMap<String, CatalogEntry>,
    /// Layer-level diagnostics.
    pub diagnostics: Vec<CatalogDiagnostic>,
}

impl DefinitionCatalog {
    /// The catalog of the workspace `workspace` (its `ws_<ULID>` identity)
    /// from `config`, validating materializer ids against
    /// `known_materializers`.
    ///
    /// A definition whose `source.workspace` is another workspace is refused
    /// (`source.workspace`, `invalid-workspace`): one workspace's
    /// configuration cannot select another's repositories.
    pub fn from_config(
        config: &EffectiveConfig,
        workspace: &str,
        known_materializers: &BTreeSet<String>,
    ) -> Self {
        let mut catalog = Self::default();
        // Layers are lowest precedence first, so a later layer's definition
        // replaces an earlier one's whole.
        let mut chosen: BTreeMap<String, (DefinitionOrigin, Value)> = BTreeMap::new();
        for layer in config.layers() {
            let Some(table) = layer.document.get(STARTING_POINTS_KEY) else {
                continue;
            };
            let scope = layer.scope.tag.clone();
            if scope != WORKSPACE_FILE_SCOPE && scope != DB_WORKSPACE_SCOPE {
                catalog.diagnostics.push(CatalogDiagnostic {
                    scope,
                    source: layer.origin.clone(),
                    message: format!(
                        "[{STARTING_POINTS_KEY}] is read only from the workspace file and the DB \
                         workspace layer; this layer's definitions are ignored"
                    ),
                });
                continue;
            }
            let Some(definitions) = table.as_object() else {
                catalog.diagnostics.push(CatalogDiagnostic {
                    scope,
                    source: layer.origin.clone(),
                    message: format!("[{STARTING_POINTS_KEY}] must be a table of definitions"),
                });
                continue;
            };
            for (name, body) in definitions {
                chosen.insert(
                    name.clone(),
                    (
                        DefinitionOrigin {
                            scope: scope.clone(),
                            source: layer.origin.clone(),
                            trusted: layer.scope.tier != ConfigScopeTier::Untrusted,
                        },
                        body.clone(),
                    ),
                );
            }
        }
        for (name, (origin, table)) in chosen {
            let entry = match parse_definition(&name, &table, known_materializers) {
                Ok(definition) if definition.workspace != workspace => CatalogEntry {
                    name: name.clone(),
                    origin,
                    table,
                    refusals: vec![DefinitionRefusal {
                        field: "source.workspace".to_string(),
                        reason: crate::definition::RefusalReason::InvalidWorkspace,
                        message: format!(
                            "names workspace {} but is defined in the configuration of {workspace}",
                            definition.workspace
                        ),
                    }],
                    definition: None,
                },
                Ok(definition) => CatalogEntry {
                    name: name.clone(),
                    origin,
                    table,
                    definition: Some(definition),
                    refusals: Vec::new(),
                },
                Err(refusals) => CatalogEntry {
                    name: name.clone(),
                    origin,
                    table,
                    definition: None,
                    refusals,
                },
            };
            catalog.entries.insert(name, entry);
        }
        catalog
    }

    /// The valid definition named `name`.
    pub fn definition(&self, name: &str) -> Option<&StartingPointDefinition> {
        self.entries.get(name).and_then(|entry| entry.definition.as_ref())
    }
}

#[cfg(test)]
mod tests {
    //! The layer rules of "Where definitions are read", on real layer views
    //! as `config-core` builds them (no mock: the catalog reads only the
    //! documents and scope tags).

    use super::*;
    use ah_config_types::policy_floor::ScopeRef;
    use ah_config_types::sandbox_profiles::ConfigLayerView;
    use serde_json::json;

    const WS: &str = "ws_01JC0000000000000000000000";
    const OTHER_WS: &str = "ws_01JC0000000000000000000001";

    fn layer(tag: &str, definitions: Value) -> ConfigLayerView {
        ConfigLayerView {
            scope: ScopeRef::new(tag, ConfigScopeTier::Configured),
            origin: Some(format!("{tag}-origin")),
            document: json!({ STARTING_POINTS_KEY: definitions }),
        }
    }

    fn known() -> BTreeSet<String> {
        BTreeSet::from(["plain-git".to_string()])
    }

    #[test]
    fn definitions_come_whole_from_the_highest_workspace_layer() {
        let config = EffectiveConfig::new(vec![
            // Lowest precedence first, as `config-core` orders them.
            layer(
                "user",
                json!({ "from-user": { "source": { "workspace": WS, "subset": "web" } } }),
            ),
            layer(
                WORKSPACE_FILE_SCOPE,
                json!({
                    "web": {
                        "source": { "workspace": WS, "repositories": ["app"] },
                        "cache": { "mode": "composable" },
                        "track": { "app": ["main"] }
                    },
                    "file-only": { "source": { "workspace": WS, "subset": "tools" } },
                    "elsewhere": { "source": { "workspace": OTHER_WS, "subset": "web" } }
                }),
            ),
            layer(
                DB_WORKSPACE_SCOPE,
                json!({ "web": { "source": { "workspace": WS, "repositories": ["lib"] } } }),
            ),
        ]);
        let catalog = DefinitionCatalog::from_config(&config, WS, &known());

        // Read from both workspace layers, from no other.
        assert_eq!(
            catalog.entries.keys().map(String::as_str).collect::<Vec<_>>(),
            vec!["elsewhere", "file-only", "web"]
        );
        assert_eq!(catalog.diagnostics.len(), 1, "{:?}", catalog.diagnostics);
        assert_eq!(catalog.diagnostics[0].scope, "user");

        // The DB workspace layer's `web` replaces the file's whole: nothing of
        // the file's cache mode or tracked refs is merged in.
        let web = catalog.definition("web").expect("web is valid");
        assert_eq!(catalog.entries["web"].origin.scope, DB_WORKSPACE_SCOPE);
        assert_eq!(
            web.selection,
            crate::definition::Selection::Repositories {
                repositories: vec!["lib".to_string()]
            }
        );
        assert_eq!(web.cache_mode, crate::definition::CacheMode::WholeWorkspace);
        assert_eq!(web.track, None);
        let file_only = &catalog.entries["file-only"];
        assert_eq!(file_only.origin.scope, WORKSPACE_FILE_SCOPE);
        assert!(file_only.definition.is_some(), "{file_only:?}");
        assert!(
            catalog.entries["web"].origin.trusted,
            "a configured layer is trusted"
        );

        // Another workspace's definition is refused, never resolved.
        let elsewhere = &catalog.entries["elsewhere"];
        assert!(elsewhere.definition.is_none());
        assert_eq!(elsewhere.refusals.len(), 1, "{elsewhere:?}");
        assert_eq!(elsewhere.refusals[0].field, "source.workspace");
        assert_eq!(
            elsewhere.refusals[0].reason,
            crate::definition::RefusalReason::InvalidWorkspace
        );
        // Negative control: in that workspace's own catalog it is valid.
        let theirs = DefinitionCatalog::from_config(&config, OTHER_WS, &known());
        assert!(theirs.definition("elsewhere").is_some());
        assert!(theirs.definition("web").is_none());
    }

    /// A definition from an `Untrusted` workspace-file layer (an in-tree
    /// file not proven to be the enrolled revision) is read but marked
    /// untrusted, so preparation does not run its recipe.
    #[test]
    fn an_untrusted_workspace_file_layer_marks_its_definitions_untrusted() {
        let mut file = layer(
            WORKSPACE_FILE_SCOPE,
            json!({ "web": { "source": { "workspace": WS, "repositories": ["app"] } } }),
        );
        file.scope = ScopeRef::new(WORKSPACE_FILE_SCOPE, ConfigScopeTier::Untrusted);
        let catalog =
            DefinitionCatalog::from_config(&EffectiveConfig::new(vec![file]), WS, &known());
        assert!(catalog.definition("web").is_some());
        assert!(!catalog.entries["web"].origin.trusted);
    }
}
