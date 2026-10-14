// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Materializer descriptors and the registry that admits them.
//!
//! A descriptor lets `ah` start an executable, so where it comes from is the
//! security boundary (`specs/Workspace-Repositories.md` §"Project materializer
//! protocol": "a downloaded workspace cannot cause arbitrary host script
//! execution through discovery"). A descriptor is registered from exactly
//! three places:
//!
//! - **built in**: the plain Git adapter that ships beside `ah`;
//! - **trusted configuration**: `[project-materializers.<id>]` in a layer whose
//!   resolved trust tier is configured — System, User, the database layers, or
//!   the workspace file at its enrolled revision. Every leaf of the entry is
//!   checked against the resolution's provenance: if any layer of another tier
//!   (repository scopes, an unenrolled workspace file, environment, `--config`,
//!   flags) declared or changed any part of it, the whole descriptor is
//!   refused and reported, never partially honoured;
//! - **Extension activation**: a `[[project_materializers]]` part of an
//!   installed Extension that trusted configuration enabled (the caller
//!   establishes that and hands the contribution over).
//!
//! Nothing is discovered from a checkout: the registry never reads files.

use ah_config_types::policy_floor::ConfigScopeTier;
use ah_config_types::project_materializers::ProjectMaterializerEntry;
use config_core::provenance::Provenance;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;

/// The configuration table descriptors are registered under.
pub const CONFIG_TABLE: &str = "project-materializers";

/// The built-in plain Git adapter's ID.
pub const PLAIN_GIT_ID: &str = "plain-git";

/// Where a descriptor came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DescriptorOrigin {
    /// Shipped with `ah`.
    Builtin,
    /// A trusted configuration layer (its policy tag, e.g. `user`).
    Configuration {
        /// The scope that declared it.
        scope: String,
    },
    /// An activated Extension.
    Extension {
        /// Extension name.
        name: String,
        /// Extension version.
        version: String,
    },
}

impl fmt::Display for DescriptorOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DescriptorOrigin::Builtin => f.write_str("built in"),
            DescriptorOrigin::Configuration { scope } => write!(f, "{scope} configuration"),
            DescriptorOrigin::Extension { name, version } => {
                write!(f, "Extension {name} {version}")
            }
        }
    }
}

/// A registered materializer.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectMaterializerDescriptor {
    /// Registry ID.
    pub id: String,
    /// Executable and leading arguments; invoked directly, never through a
    /// shell.
    pub argv: Vec<String>,
    /// Protocol version it speaks.
    pub protocol_version: u32,
    /// Configuration sent with every request.
    pub config: Option<Value>,
    /// Capabilities it may need.
    pub required_capabilities: Vec<String>,
    /// Where it came from.
    pub origin: DescriptorOrigin,
}

/// A materializer an activated Extension contributes.
#[derive(Clone, Debug, PartialEq)]
pub struct ExtensionMaterializer {
    /// Extension name.
    pub extension: String,
    /// Extension version.
    pub version: String,
    /// Descriptor ID.
    pub id: String,
    /// Absolute executable path (inside the Extension) and arguments.
    pub argv: Vec<String>,
    /// Protocol version.
    pub protocol_version: u32,
    /// Configuration.
    pub config: Option<Value>,
    /// Capabilities.
    pub required_capabilities: Vec<String>,
}

/// A descriptor that was found and not registered, with the reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefusedDescriptor {
    /// The ID it was declared under.
    pub id: String,
    /// Why it was not registered.
    pub reason: String,
}

/// The registered descriptors and the refused ones.
#[derive(Clone, Debug, Default)]
pub struct ProjectMaterializerRegistry {
    descriptors: BTreeMap<String, ProjectMaterializerDescriptor>,
    refused: Vec<RefusedDescriptor>,
}

/// Whether `id` is a valid descriptor ID: it is used as a dotted configuration
/// key segment, so it cannot contain a dot.
pub fn is_valid_id(id: &str) -> bool {
    let mut chars = id.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && id.len() <= 64
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

impl ProjectMaterializerRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a built-in descriptor. Built-ins are registered first; a
    /// trusted configuration entry with the same ID replaces it (a user may
    /// point `plain-git` at another build).
    pub fn register_builtin(&mut self, descriptor: ProjectMaterializerDescriptor) {
        self.descriptors.insert(descriptor.id.clone(), descriptor);
    }

    /// Register every `[project-materializers.<id>]` entry of a resolved
    /// configuration that only configured-tier layers contributed to. The
    /// others are recorded in [`refused`](Self::refused).
    pub fn register_from_configuration(&mut self, resolved: &Value, provenance: &Provenance) {
        let Some(table) = resolved.get(CONFIG_TABLE) else {
            return;
        };
        let Some(entries) = table.as_object() else {
            self.refuse(CONFIG_TABLE, format!("[{CONFIG_TABLE}] is not a table"));
            return;
        };
        for (id, entry) in entries {
            if !is_valid_id(id) {
                self.refuse(
                    id,
                    "the ID must be lowercase letters, digits, '-' or '_'".to_string(),
                );
                continue;
            }
            let prefix = format!("{CONFIG_TABLE}.{id}");
            let mut untrusted = Vec::new();
            let mut declaring_scope = None;
            for (key, history) in &provenance.changes {
                if key != &prefix && !key.starts_with(&format!("{prefix}.")) {
                    continue;
                }
                for (scope, _) in history {
                    let tier = provenance.trust_tier(*scope);
                    if tier != ConfigScopeTier::Configured {
                        untrusted.push(format!("{} ({tier})", scope.policy_tag()));
                    } else if declaring_scope.is_none() {
                        declaring_scope = Some(scope.policy_tag().to_string());
                    }
                }
            }
            if !untrusted.is_empty() {
                untrusted.sort();
                untrusted.dedup();
                self.refuse(
                    id,
                    format!(
                        "declared or changed by untrusted configuration ({}); a materializer is \
                         registered only from trusted configuration or an activated Extension",
                        untrusted.join(", ")
                    ),
                );
                continue;
            }
            let Some(scope) = declaring_scope else {
                // No provenance for any leaf: nothing can vouch for it.
                self.refuse(id, "no configuration layer is recorded for it".to_string());
                continue;
            };
            let parsed: ProjectMaterializerEntry = match serde_json::from_value(entry.clone()) {
                Ok(parsed) => parsed,
                Err(error) => {
                    self.refuse(id, format!("malformed descriptor: {error}"));
                    continue;
                }
            };
            match descriptor_from_parts(
                id,
                parsed.argv,
                parsed.protocol_version,
                parsed.config.map(|config| Value::Object(config.into_iter().collect())),
                parsed.required_capabilities,
                DescriptorOrigin::Configuration { scope },
            ) {
                Ok(descriptor) => {
                    self.descriptors.insert(id.clone(), descriptor);
                }
                Err(reason) => self.refuse(id, reason),
            }
        }
    }

    /// Register a materializer an activated Extension contributes. An ID that
    /// trusted configuration already registered is kept (configuration is
    /// the more specific choice) and the contribution is reported.
    pub fn register_extension(&mut self, contribution: ExtensionMaterializer) {
        if let Some(existing) = self.descriptors.get(&contribution.id) {
            if !matches!(existing.origin, DescriptorOrigin::Builtin) {
                let reason = format!(
                    "Extension {} contributes it, but {} already registers it",
                    contribution.extension, existing.origin
                );
                self.refuse(&contribution.id.clone(), reason);
                return;
            }
        }
        let origin = DescriptorOrigin::Extension {
            name: contribution.extension.clone(),
            version: contribution.version.clone(),
        };
        match descriptor_from_parts(
            &contribution.id,
            contribution.argv,
            contribution.protocol_version,
            contribution.config,
            contribution.required_capabilities,
            origin,
        ) {
            Ok(descriptor) => {
                self.descriptors.insert(descriptor.id.clone(), descriptor);
            }
            Err(reason) => self.refuse(&contribution.id, reason),
        }
    }

    /// The registered descriptor `id`.
    pub fn get(&self, id: &str) -> Option<&ProjectMaterializerDescriptor> {
        self.descriptors.get(id)
    }

    /// Every registered descriptor.
    pub fn descriptors(&self) -> impl Iterator<Item = &ProjectMaterializerDescriptor> {
        self.descriptors.values()
    }

    /// The descriptors that were found and not registered.
    pub fn refused(&self) -> &[RefusedDescriptor] {
        &self.refused
    }

    /// Look `id` up, explaining a miss: why a declaration of it was refused,
    /// or which IDs are registered.
    pub fn select(&self, id: &str) -> Result<&ProjectMaterializerDescriptor, String> {
        if let Some(descriptor) = self.get(id) {
            return Ok(descriptor);
        }
        let refusals: Vec<&RefusedDescriptor> =
            self.refused.iter().filter(|refused| refused.id == id).collect();
        if !refusals.is_empty() {
            let reasons: Vec<&str> = refusals.iter().map(|r| r.reason.as_str()).collect();
            return Err(format!(
                "materializer {id} is not registered: {}",
                reasons.join("; ")
            ));
        }
        let known: Vec<&str> = self.descriptors.keys().map(String::as_str).collect();
        Err(format!(
            "materializer {id} is not registered (registered: {})",
            if known.is_empty() {
                "none".to_string()
            } else {
                known.join(", ")
            }
        ))
    }

    fn refuse(&mut self, id: &str, reason: String) {
        self.refused.push(RefusedDescriptor {
            id: id.to_string(),
            reason,
        });
    }
}

/// Whether `program` is an absolute path or a bare name (no separator), the
/// two forms a descriptor's `argv[0]` may take.
fn is_absolute_or_bare(program: &str) -> bool {
    let path = std::path::Path::new(program);
    path.is_absolute() || (!program.contains('/') && !program.contains('\\') && program != "..")
}

/// Build and check a descriptor.
fn descriptor_from_parts(
    id: &str,
    argv: Vec<String>,
    protocol_version: u32,
    config: Option<Value>,
    required_capabilities: Vec<String>,
    origin: DescriptorOrigin,
) -> Result<ProjectMaterializerDescriptor, String> {
    if !is_valid_id(id) {
        return Err("the ID must be lowercase letters, digits, '-' or '_'".to_string());
    }
    match argv.first() {
        None => return Err("argv is empty".to_string()),
        Some(program) if program.is_empty() => return Err("argv[0] is empty".to_string()),
        Some(program) if !is_absolute_or_bare(program) => {
            // `./tool` or `bin/tool` would name a file relative to wherever
            // `ah` runs — a checkout could put the executable there.
            return Err(format!(
                "argv[0] {program:?} must be an absolute path or a program name looked up on PATH"
            ));
        }
        Some(_) => {}
    }
    if argv.iter().any(|arg| arg.contains('\0')) {
        return Err("an argument contains a NUL".to_string());
    }
    for capability in &required_capabilities {
        if !crate::capability::is_known(capability) {
            return Err(format!(
                "capability {capability} is not in the protocol's vocabulary"
            ));
        }
    }
    if let Some(config) = &config {
        if !config.is_object() {
            return Err("config must be a table".to_string());
        }
    }
    // The version is checked when the descriptor is used, with a typed error
    // (`ProjectMaterializerError::UnsupportedProtocolVersion`), so a descriptor
    // for a newer protocol is listed and explained rather than silently dropped.
    Ok(ProjectMaterializerDescriptor {
        id: id.to_string(),
        argv,
        protocol_version,
        config,
        required_capabilities,
        origin,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use config_core::Scope;
    use serde_json::json;

    fn provenance_for(entries: &[(&str, Scope)]) -> Provenance {
        let mut provenance = Provenance::default();
        for (key, scope) in entries {
            provenance.winner.insert(key.to_string(), *scope);
            provenance
                .changes
                .entry(key.to_string())
                .or_default()
                .push((*scope, json!("x")));
        }
        provenance
    }

    fn resolved() -> Value {
        json!({"project-materializers": {"fixture": {
            "argv": ["/opt/fixture", "--flag"],
            "protocol-version": 1,
        }}})
    }

    /// A descriptor only User scope contributed is registered with its origin.
    #[test]
    fn user_scope_descriptor_is_registered() {
        let provenance = provenance_for(&[
            ("project-materializers.fixture.argv", Scope::User),
            (
                "project-materializers.fixture.protocol-version",
                Scope::User,
            ),
        ]);
        let mut registry = ProjectMaterializerRegistry::new();
        registry.register_from_configuration(&resolved(), &provenance);
        let descriptor = registry.select("fixture").expect("registered");
        assert_eq!(descriptor.argv, vec!["/opt/fixture", "--flag"]);
        assert_eq!(
            descriptor.origin,
            DescriptorOrigin::Configuration {
                scope: "user".to_string()
            }
        );
        assert!(registry.refused().is_empty());
    }

    /// One leaf from the repository scope — even only `argv`, with the rest
    /// from User — refuses the whole descriptor and says why.
    #[test]
    fn any_untrusted_leaf_refuses_the_descriptor() {
        for untrusted in [
            Scope::Repo,
            Scope::RepoUser,
            Scope::WorkspaceFile,
            Scope::CliConfig,
        ] {
            let provenance = provenance_for(&[
                ("project-materializers.fixture.argv", untrusted),
                (
                    "project-materializers.fixture.protocol-version",
                    Scope::User,
                ),
            ]);
            let mut registry = ProjectMaterializerRegistry::new();
            registry.register_from_configuration(&resolved(), &provenance);
            let error = registry.select("fixture").expect_err("refused");
            assert!(
                error.contains(untrusted.policy_tag()),
                "{untrusted:?}: {error}"
            );
        }
    }

    /// A trusted entry whose executable is a path relative to the working
    /// directory is refused: run from a checkout, it would start a file the
    /// checkout supplies. An absolute path and a bare name are accepted.
    #[test]
    fn relative_executable_paths_are_refused() {
        let provenance = provenance_for(&[
            ("project-materializers.fixture.argv", Scope::User),
            (
                "project-materializers.fixture.protocol-version",
                Scope::User,
            ),
        ]);
        let absolute = std::env::temp_dir().join("materializer").display().to_string();
        for (program, accepted) in [
            ("./tools/materializer", false),
            ("tools/materializer", false),
            ("..\\materializer.exe", false),
            (absolute.as_str(), true),
            ("materializer", true),
        ] {
            let resolved = json!({"project-materializers": {"fixture": {
                "argv": [program],
                "protocol-version": 1,
            }}});
            let mut registry = ProjectMaterializerRegistry::new();
            registry.register_from_configuration(&resolved, &provenance);
            assert_eq!(
                registry.select("fixture").is_ok(),
                accepted,
                "{program}: {:?}",
                registry.refused()
            );
        }
    }

    /// The workspace file's tier is the loaded layer's: at its enrolled
    /// revision (configured) it registers.
    #[test]
    fn trusted_workspace_file_layer_registers() {
        let mut provenance = provenance_for(&[
            ("project-materializers.fixture.argv", Scope::WorkspaceFile),
            (
                "project-materializers.fixture.protocol-version",
                Scope::WorkspaceFile,
            ),
        ]);
        provenance.layer_tiers.insert(Scope::WorkspaceFile, ConfigScopeTier::Configured);
        let mut registry = ProjectMaterializerRegistry::new();
        registry.register_from_configuration(&resolved(), &provenance);
        assert!(
            registry.select("fixture").is_ok(),
            "{:?}",
            registry.refused()
        );
    }
}
