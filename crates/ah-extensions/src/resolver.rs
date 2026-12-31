// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Extension reference parsing and the effective-set resolver.
//!
//! [`ExtensionRef`] parses `name[@version]` references. [`resolve`] turns a list
//! of [`Extension`]s into a deduplicated, ordered [`EffectiveExtensionSet`], reporting
//! conflicts — a clashing MCP server name or credential injection target
//! across two Extensions — as errors rather than silently merging them.

use std::collections::HashMap;
use std::str::FromStr;

use ah_config_types::agent_config::validate::validate_folder_name;

use crate::schema::{Extension, ExtensionError};

/// Whether `name` is spelled as an Extension's name is: as the name of a folder,
/// which it has in the store ([`validate_folder_name`]), and without `.`, for it
/// is one segment of a configuration key.
pub fn is_extension_name(name: &str) -> bool {
    validate_folder_name(name).is_ok() && !name.contains('.')
}

/// A typed `name[@version]` Extension reference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionRef {
    /// The Extension name.
    pub name: String,
    /// An optional pinned version. `None` means "latest / unpinned".
    pub version: Option<String>,
}

impl ExtensionRef {
    /// Construct a reference from a name and optional version.
    pub fn new(name: impl Into<String>, version: Option<String>) -> Self {
        ExtensionRef {
            name: name.into(),
            version,
        }
    }
}

impl FromStr for ExtensionRef {
    type Err = ExtensionError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        let (name, version) = match trimmed.split_once('@') {
            Some((name, version)) => (name.trim(), Some(version.trim())),
            None => (trimmed, None),
        };
        if !is_extension_name(name) || version.is_some_and(str::is_empty) {
            return Err(ExtensionError::InvalidReference(s.to_string()));
        }
        Ok(ExtensionRef::new(name, version.map(str::to_string)))
    }
}

impl std::fmt::Display for ExtensionRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.version {
            Some(version) => write!(f, "{}@{}", self.name, version),
            None => write!(f, "{}", self.name),
        }
    }
}

/// A deduplicated, ordered set of Extensions with no cross-Extension conflicts.
#[derive(Clone, Debug)]
pub struct EffectiveExtensionSet {
    /// The effective Extensions, in first-seen order.
    pub extras: Vec<Extension>,
}

impl EffectiveExtensionSet {
    /// The number of Extensions in the effective set.
    pub fn len(&self) -> usize {
        self.extras.len()
    }

    /// True when the effective set is empty.
    pub fn is_empty(&self) -> bool {
        self.extras.is_empty()
    }
}

/// Resolve a list of [`Extension`]s into a deduplicated, ordered
/// [`EffectiveExtensionSet`].
///
/// - **Dedup**: an Extension that appears twice with the *same* version identity
///   (name + version + content hash) is collapsed to its first occurrence,
///   preserving order. The same `name` with a *different* identity is an
///   ambiguous request and yields [`ExtensionError::VersionConflict`].
/// - **Conflicts across the deduped set**: two different Extensions that declare
///   the same MCP server name yield [`ExtensionError::McpServerConflict`]; two
///   that inject a credential into the same target yield
///   [`ExtensionError::CredentialInjectionConflict`]. These are reported, never
///   silently merged.
pub fn resolve<I>(extras: I) -> Result<EffectiveExtensionSet, ExtensionError>
where
    I: IntoIterator<Item = Extension>,
{
    let mut effective: Vec<Extension> = Vec::new();
    // name -> version identity string; used to dedup and to detect version
    // conflicts on the same name.
    let mut seen_identity: HashMap<String, String> = HashMap::new();

    for extra in extras {
        let name = extra.name().to_string();
        let identity = extra.version_identity().to_string();
        if let Some(existing) = seen_identity.get(&name) {
            if existing == &identity {
                // Exact duplicate — dedup, preserving the first occurrence.
                continue;
            }
            return Err(ExtensionError::VersionConflict {
                name,
                first: existing.clone(),
                second: identity,
            });
        }
        seen_identity.insert(name, identity);
        effective.push(extra);
    }

    // Cross-Extension conflict detection over the deduplicated set. Within a single
    // Extension, uniqueness is already enforced by `ExtensionManifest::validate`, so any
    // collision here is genuinely across two distinct Extensions.
    let mut mcp_owner: HashMap<String, String> = HashMap::new();
    let mut inject_owner: HashMap<String, String> = HashMap::new();
    for extra in &effective {
        let extra_name = extra.name().to_string();
        for server in &extra.manifest.mcp_servers {
            if let Some(first) = mcp_owner.insert(server.name.clone(), extra_name.clone()) {
                return Err(ExtensionError::McpServerConflict {
                    server: server.name.clone(),
                    first,
                    second: extra_name,
                });
            }
        }
        for credential in &extra.manifest.credentials {
            let target = credential.inject_as.target_key();
            if let Some(first) = inject_owner.insert(target.clone(), extra_name.clone()) {
                return Err(ExtensionError::CredentialInjectionConflict {
                    target,
                    first,
                    second: extra_name,
                });
            }
        }
    }

    Ok(EffectiveExtensionSet { extras: effective })
}
