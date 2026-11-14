// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The starting-point descriptor of a workspace (milestone WA3).
//!
//! `specs/Workspace-Repositories.md` § "Full workspace starting points and
//! session views" extends a starting point from one repository and commit to a
//! workspace: the source revision, the commit of every repository, the
//! dependency closure, the materializer and its version, the build recipe and
//! the platform and toolchain. A named starting point
//! (`specs/Named-Starting-Points.md` § "Definition") resolves to this
//! descriptor; this module owns only the descriptor and its cache key.
//!
//! **Cache key.** Two preparations may share a prepared baseline exactly when
//! they would produce the same content for the same tenant. The key is
//! therefore the SHA-256 of the canonical JSON of the *semantic* inputs
//! ([`DescriptorKeyInputs`]) plus the tenant, and of nothing else: the place a
//! workspace is checked out, the preparer's cache directory or the materializer
//! executable's path are *incidental* (they change where the content is, not
//! what it is) and are kept out of the key by construction, because the
//! descriptor stores them in [`IncidentalPaths`], which the key never reads.
//! The tenant is part of the key so that a baseline prepared for one tenant is
//! never offered to another, even when the inputs are identical.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The version of the cache-key derivation. Bumped whenever the set or the
/// encoding of the keyed inputs changes, so an old key never collides with a
/// new derivation.
pub const WORKSPACE_STARTING_POINT_KEY_VERSION: u32 = 1;

/// The workspace source revision a descriptor was resolved from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DescriptorSource {
    /// The workspace identity (`ws_<ULID>`) when enrolled, otherwise the
    /// source's canonical repository URL. Never a local path.
    pub workspace: String,
    /// The commit of the workspace source (the membership repository).
    pub commit: String,
}

/// One repository of the resolved layout.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DescriptorRepository {
    /// The pinned commit.
    pub commit: String,
    /// The path relative to the workspace root. Part of the key: moving a
    /// repository changes the prepared layout and its build outputs.
    pub path: String,
}

/// The materializer that mapped the selection to the layout.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DescriptorMaterializer {
    /// The materializer id (`plain-git`, `reprobuild`, ...).
    pub id: String,
    /// Its implementation version as `describe` reports it.
    pub version: String,
    /// The protocol version it speaks.
    pub protocol_version: u32,
}

/// The recipe that builds the prepared layout.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DescriptorRecipe {
    /// The recipe's commands, in order. Empty for a clean clone.
    pub commands: Vec<Vec<String>>,
    /// Environment the recipe sets, by name.
    pub environment: BTreeMap<String, String>,
}

/// The platform and toolchain the baseline is prepared for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DescriptorPlatform {
    /// `std::env::consts::OS` spelling (`linux`, `macos`, `windows`).
    pub os: String,
    /// `std::env::consts::ARCH` spelling (`x86_64`, `aarch64`).
    pub arch: String,
    /// Toolchain identities by name (`rustc` → `1.94.1`, `nix` → a store
    /// path digest). Whatever the recipe's outputs depend on.
    pub toolchain: BTreeMap<String, String>,
}

impl DescriptorPlatform {
    /// The running host's OS and architecture with `toolchain`.
    pub fn host(toolchain: BTreeMap<String, String>) -> Self {
        Self {
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            toolchain,
        }
    }
}

/// Every input that decides the content of a prepared baseline. The cache key
/// hashes exactly this value and the tenant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DescriptorKeyInputs {
    /// The workspace source revision.
    pub source: DescriptorSource,
    /// Every repository of the layout, by stable id.
    pub commit_map: BTreeMap<String, DescriptorRepository>,
    /// The dependency closure of the selection: the repository ids the
    /// baseline holds, sorted.
    pub closure: Vec<String>,
    /// The materializer and its version.
    pub materializer: DescriptorMaterializer,
    /// The build recipe.
    pub recipe: DescriptorRecipe,
    /// The platform and toolchain.
    pub platform: DescriptorPlatform,
}

/// Where things are on the preparing host. Recorded for diagnostics; never
/// part of the cache key.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncidentalPaths {
    /// Where the workspace source was read from.
    pub source_checkout: Option<PathBuf>,
    /// The preparer's cache directory.
    pub preparer_cache: Option<PathBuf>,
    /// The materializer executable.
    pub materializer_executable: Option<PathBuf>,
}

/// The starting-point descriptor of a workspace or a subset of one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceStartingPointDescriptor {
    /// The tenant (organization) the baseline is prepared for.
    pub tenant: String,
    /// The semantic inputs.
    pub inputs: DescriptorKeyInputs,
    /// Incidental locations, excluded from the key.
    #[serde(default)]
    pub incidental: IncidentalPaths,
}

/// The value the cache key hashes: the derivation version, the tenant and the
/// semantic inputs. A private type, so nothing else can be added to the key
/// without changing this module.
#[derive(Serialize)]
struct KeyMaterial<'a> {
    version: u32,
    tenant: &'a str,
    inputs: &'a DescriptorKeyInputs,
}

impl WorkspaceStartingPointDescriptor {
    /// The cache key: `wsp1-` and the hex SHA-256 of the canonical JSON of
    /// the derivation version, the tenant and [`DescriptorKeyInputs`].
    ///
    /// The JSON is canonical because every map is a `BTreeMap` (sorted keys)
    /// and every struct serializes its fields in declaration order, so equal
    /// values always encode to equal bytes. The closure is sorted and
    /// de-duplicated before hashing: it is a set.
    pub fn cache_key(&self) -> String {
        let mut inputs = self.inputs.clone();
        inputs.closure.sort();
        inputs.closure.dedup();
        let material = KeyMaterial {
            version: WORKSPACE_STARTING_POINT_KEY_VERSION,
            tenant: &self.tenant,
            inputs: &inputs,
        };
        // Serializing plain strings, integers and sorted maps cannot fail.
        let bytes = serde_json::to_vec(&material).unwrap_or_default();
        let digest = Sha256::digest(&bytes);
        let mut key = String::with_capacity(5 + 64);
        key.push_str("wsp1-");
        for byte in digest {
            key.push_str(&format!("{byte:02x}"));
        }
        key
    }

    /// The repositories of the layout outside `selection`'s closure: the ones
    /// a session view over `selection` parks. `selection` must be a subset of
    /// the descriptor's closure; ids it names that the closure lacks are
    /// returned as the error.
    pub fn excluded_by(&self, selection: &[String]) -> Result<Vec<String>, Vec<String>> {
        let unknown: Vec<String> = selection
            .iter()
            .filter(|id| !self.inputs.closure.contains(id))
            .cloned()
            .collect();
        if !unknown.is_empty() {
            return Err(unknown);
        }
        let mut excluded: Vec<String> = self
            .inputs
            .closure
            .iter()
            .filter(|id| !selection.contains(id))
            .cloned()
            .collect();
        excluded.sort();
        excluded.dedup();
        Ok(excluded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptor() -> WorkspaceStartingPointDescriptor {
        WorkspaceStartingPointDescriptor {
            tenant: "org-a".into(),
            inputs: DescriptorKeyInputs {
                source: DescriptorSource {
                    workspace: "ws_01".into(),
                    commit: "c0".into(),
                },
                commit_map: BTreeMap::from([(
                    "app".to_string(),
                    DescriptorRepository {
                        commit: "c1".into(),
                        path: "app".into(),
                    },
                )]),
                closure: vec!["app".into()],
                materializer: DescriptorMaterializer {
                    id: "plain-git".into(),
                    version: "1".into(),
                    protocol_version: 1,
                },
                recipe: DescriptorRecipe {
                    commands: vec![],
                    environment: BTreeMap::new(),
                },
                platform: DescriptorPlatform::host(BTreeMap::new()),
            },
            incidental: IncidentalPaths::default(),
        }
    }

    #[test]
    fn closure_order_does_not_change_the_key() {
        let mut a = descriptor();
        a.inputs.closure = vec!["b".into(), "a".into()];
        let mut b = descriptor();
        b.inputs.closure = vec!["a".into(), "b".into(), "a".into()];
        assert_eq!(a.cache_key(), b.cache_key());
    }

    #[test]
    fn excluded_by_names_unknown_selection() {
        let d = descriptor();
        assert_eq!(d.excluded_by(&["zzz".into()]), Err(vec!["zzz".to_string()]));
        assert_eq!(d.excluded_by(&["app".into()]), Ok(vec![]));
        assert_eq!(d.excluded_by(&[]), Ok(vec!["app".to_string()]));
    }
}
