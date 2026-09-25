// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Extra reference parsing and the effective-set resolver.
//!
//! [`ExtraRef`] parses `name[@version]` references. [`resolve`] turns a list
//! of [`Extra`]s into a deduplicated, ordered [`EffectiveExtraSet`], reporting
//! conflicts — a clashing MCP server name or credential injection target
//! across two Extras — as errors rather than silently merging them.

use std::collections::HashMap;
use std::str::FromStr;

use crate::schema::{Extra, ExtraError};

/// A typed `name[@version]` Extra reference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtraRef {
    /// The Extra name.
    pub name: String,
    /// An optional pinned version. `None` means "latest / unpinned".
    pub version: Option<String>,
}

impl ExtraRef {
    /// Construct a reference from a name and optional version.
    pub fn new(name: impl Into<String>, version: Option<String>) -> Self {
        ExtraRef {
            name: name.into(),
            version,
        }
    }
}

impl FromStr for ExtraRef {
    type Err = ExtraError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err(ExtraError::InvalidReference(s.to_string()));
        }
        match trimmed.split_once('@') {
            Some((name, version)) => {
                let name = name.trim();
                let version = version.trim();
                if name.is_empty() || version.is_empty() {
                    return Err(ExtraError::InvalidReference(s.to_string()));
                }
                Ok(ExtraRef {
                    name: name.to_string(),
                    version: Some(version.to_string()),
                })
            }
            None => Ok(ExtraRef {
                name: trimmed.to_string(),
                version: None,
            }),
        }
    }
}

impl std::fmt::Display for ExtraRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.version {
            Some(version) => write!(f, "{}@{}", self.name, version),
            None => write!(f, "{}", self.name),
        }
    }
}

/// A deduplicated, ordered set of Extras with no cross-Extra conflicts.
#[derive(Clone, Debug)]
pub struct EffectiveExtraSet {
    /// The effective Extras, in first-seen order.
    pub extras: Vec<Extra>,
}

impl EffectiveExtraSet {
    /// The number of Extras in the effective set.
    pub fn len(&self) -> usize {
        self.extras.len()
    }

    /// True when the effective set is empty.
    pub fn is_empty(&self) -> bool {
        self.extras.is_empty()
    }
}

/// Resolve a list of [`Extra`]s into a deduplicated, ordered
/// [`EffectiveExtraSet`].
///
/// - **Dedup**: an Extra that appears twice with the *same* version identity
///   (name + version + content hash) is collapsed to its first occurrence,
///   preserving order. The same `name` with a *different* identity is an
///   ambiguous request and yields [`ExtraError::VersionConflict`].
/// - **Conflicts across the deduped set**: two different Extras that declare
///   the same MCP server name yield [`ExtraError::McpServerConflict`]; two
///   that inject a credential into the same target yield
///   [`ExtraError::CredentialInjectionConflict`]. These are reported, never
///   silently merged.
pub fn resolve<I>(extras: I) -> Result<EffectiveExtraSet, ExtraError>
where
    I: IntoIterator<Item = Extra>,
{
    let mut effective: Vec<Extra> = Vec::new();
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
            return Err(ExtraError::VersionConflict {
                name,
                first: existing.clone(),
                second: identity,
            });
        }
        seen_identity.insert(name, identity);
        effective.push(extra);
    }

    // Cross-Extra conflict detection over the deduplicated set. Within a single
    // Extra, uniqueness is already enforced by `ExtraManifest::validate`, so any
    // collision here is genuinely across two distinct Extras.
    let mut mcp_owner: HashMap<String, String> = HashMap::new();
    let mut inject_owner: HashMap<String, String> = HashMap::new();
    for extra in &effective {
        let extra_name = extra.name().to_string();
        for server in &extra.manifest.mcp_servers {
            if let Some(first) = mcp_owner.insert(server.name.clone(), extra_name.clone()) {
                return Err(ExtraError::McpServerConflict {
                    server: server.name.clone(),
                    first,
                    second: extra_name,
                });
            }
        }
        for credential in &extra.manifest.credentials {
            let target = credential.inject_as.target_key();
            if let Some(first) = inject_owner.insert(target.clone(), extra_name.clone()) {
                return Err(ExtraError::CredentialInjectionConflict {
                    target,
                    first,
                    second: extra_name,
                });
            }
        }
    }

    Ok(EffectiveExtraSet { extras: effective })
}

/// Extension reference type alias for `ExtraRef`.
pub type ExtensionRef = ExtraRef;
/// Effective extension set type alias for `EffectiveExtraSet`.
pub type EffectiveExtensionSet = EffectiveExtraSet;
