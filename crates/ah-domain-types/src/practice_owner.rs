// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The owner key of a practice-owned server resource
//! (`specs/Enabled-Practices.md` § "Practice-owned server resources",
//! `specs/Extensions.md` § "Owned-resource reconciliation").
//!
//! An Extension that declares `[[schedules]]` (and, from EP11,
//! `[[persistent_agents]]`) owns one server resource per declared part per
//! **instantiation scope** in which it is effectively enabled. Every such
//! resource carries the key `(tenant, extension, part kind, part id,
//! instantiation scope)`; the tenant is the row's own `org_id`, so this module
//! models the other four. The part kind is part of the key for every kind, so
//! one reconciler serves all of them and a schedule and a persistent agent
//! that share a part id never collide.
//!
//! Pure data: no IO, no resolution logic.

use std::fmt;

use serde::{Deserialize, Serialize};

/// The part kind of a scheduled task an Extension's `[[schedules]]` part
/// materializes.
pub const SCHEDULE_PART_KIND: &str = "schedule";

/// Where an owned resource is instantiated: once per enrolled workspace, or
/// once per repository of an enrolled workspace, as the part's `scope`
/// declares.
///
/// A repository scope names its workspace too: a repository's configuration
/// resolves beneath its workspace's layers, and deleting the workspace retires
/// the resources of its repositories with its own.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InstantiationScope {
    /// One instance per workspace, by its `ws_<ULID>` catalog identity.
    Workspace {
        /// The workspace identity.
        workspace_id: String,
    },
    /// One instance per repository: the workspace's identity and the
    /// repository's catalog id (`repos.id`, the key of its DB repository
    /// configuration layer).
    Repository {
        /// The identity of the workspace the repository belongs to.
        workspace_id: String,
        /// The repository's catalog id.
        repository_id: i64,
    },
}

impl InstantiationScope {
    /// The workspace the scope belongs to.
    pub fn workspace_id(&self) -> &str {
        match self {
            Self::Workspace { workspace_id } | Self::Repository { workspace_id, .. } => {
                workspace_id
            }
        }
    }

    /// The repository of a repository scope.
    pub fn repository_id(&self) -> Option<i64> {
        match self {
            Self::Workspace { .. } => None,
            Self::Repository { repository_id, .. } => Some(*repository_id),
        }
    }

    /// The scope token a part declares (`workspace` | `repository`).
    pub fn kind_token(&self) -> &'static str {
        match self {
            Self::Workspace { .. } => "workspace",
            Self::Repository { .. } => "repository",
        }
    }

    /// The canonical text form, stored in the `owner_scope` column and
    /// compared by the reconciler: `workspace:<ws>` or
    /// `repository:<ws>/<repository id>`.
    pub fn canonical(&self) -> String {
        self.to_string()
    }

    /// Parse [`Self::canonical`]'s form back.
    pub fn parse_canonical(text: &str) -> Option<Self> {
        if let Some(workspace_id) = text.strip_prefix("workspace:") {
            return (!workspace_id.is_empty() && !workspace_id.contains('/')).then(|| {
                Self::Workspace {
                    workspace_id: workspace_id.to_string(),
                }
            });
        }
        let rest = text.strip_prefix("repository:")?;
        let (workspace_id, repository) = rest.rsplit_once('/')?;
        if workspace_id.is_empty() {
            return None;
        }
        Some(Self::Repository {
            workspace_id: workspace_id.to_string(),
            repository_id: repository.parse().ok()?,
        })
    }
}

impl fmt::Display for InstantiationScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Workspace { workspace_id } => write!(f, "workspace:{workspace_id}"),
            Self::Repository {
                workspace_id,
                repository_id,
            } => write!(f, "repository:{workspace_id}/{repository_id}"),
        }
    }
}

/// The owner key of a practice-owned resource within its tenant:
/// `(extension, part kind, part id, instantiation scope)`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PracticeOwnerKey {
    /// The owning Extension's name.
    pub extension: String,
    /// The part kind (`schedule`; `persistent_agent` from EP11).
    pub part_kind: String,
    /// The part's `id`, unique within the Extension's parts of that kind.
    pub part_id: String,
    /// Where the resource is instantiated.
    pub scope: InstantiationScope,
}

impl PracticeOwnerKey {
    /// The reserved name an owned scheduled task carries
    /// (`specs/Scheduled-Tasks.md` § "Planned Changes: Extension-Owned
    /// Schedules", item 3): derived from the whole key, so the existing
    /// `(org_id, name)` uniqueness also makes the key unique — two servers
    /// materializing the same key concurrently collide on the name — and a
    /// manual task, whose name may not start with [`RESERVED_NAME_PREFIX`],
    /// can never take it.
    pub fn reserved_name(&self) -> String {
        format!(
            "{RESERVED_NAME_PREFIX}{}/{}/{}@{}",
            self.extension, self.part_kind, self.part_id, self.scope
        )
    }
}

impl fmt::Display for PracticeOwnerKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}/{}/{} at {}",
            self.extension, self.part_kind, self.part_id, self.scope
        )
    }
}

/// The prefix of every owned resource's reserved name; a manually created
/// scheduled task may not use it.
pub const RESERVED_NAME_PREFIX: &str = "practice:";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_scope_round_trips() {
        for scope in [
            InstantiationScope::Workspace {
                workspace_id: "ws_01J9Z3K7Q8M2N4P6R8S0T2V4W6".into(),
            },
            InstantiationScope::Repository {
                workspace_id: "ws_01J9Z3K7Q8M2N4P6R8S0T2V4W6".into(),
                repository_id: 42,
            },
        ] {
            assert_eq!(
                InstantiationScope::parse_canonical(&scope.canonical()),
                Some(scope.clone()),
                "{scope}"
            );
        }
        for bad in [
            "",
            "workspace:",
            "workspace:a/b",
            "repository:ws/x",
            "repository:/3",
            "org:x",
        ] {
            assert_eq!(InstantiationScope::parse_canonical(bad), None, "{bad}");
        }
    }

    #[test]
    fn reserved_name_carries_the_whole_key() {
        let key = |kind: &str| PracticeOwnerKey {
            extension: "agents-branch-workflow".into(),
            part_kind: kind.into(),
            part_id: "promotion-check".into(),
            scope: InstantiationScope::Repository {
                workspace_id: "ws_A".into(),
                repository_id: 7,
            },
        };
        assert_eq!(
            key(SCHEDULE_PART_KIND).reserved_name(),
            "practice:agents-branch-workflow/schedule/promotion-check@repository:ws_A/7"
        );
        assert_ne!(
            key(SCHEDULE_PART_KIND).reserved_name(),
            key("persistent_agent").reserved_name()
        );
    }
}
