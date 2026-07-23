// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Provenance tracking for configuration values

use serde_json::Value as J;
use std::collections::{BTreeMap, BTreeSet};

/// Configuration scope precedence order.
///
/// `Ord` **is** precedence: a variant that sorts *higher* wins the ordinary
/// merge against a variant that sorts lower. The four `Db*` variants are the
/// database configuration source (org, team, workspace, and repository), injected
/// as pre-built JSON at the positions defined in Configuration.md
/// (§"Configuration Layers and Precedence"):
///
/// `System < DbOrg < DbTeam < User < DbWorkspace < Repo < DbRepo < RepoUser <
/// Env < CliConfig < Flags`.
///
/// The organization tier ([`Scope::DbOrg`]) sits just above `System` — the
/// broadest, most-foundational database tier — and the team tier
/// ([`Scope::DbTeam`]) sits just above it. Team is more specific and so wins the
/// ordinary merge; but because CFG1's universal pins mask foundation-upward, an
/// `org`-tier pin binds the team tier (an org pin cannot be overridden by a team
/// value).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Scope {
    /// `/etc/agent-harbor/config.toml` (machine defaults, lowest precedence).
    System,
    /// Database **organization** layer — the broadest database tier, just above
    /// System and below the team tier. Higher pin-trust: an org pin binds the
    /// team tier.
    DbOrg,
    /// Database **team** layer — more specific than the org tier and just above
    /// it, subordinate to org pins. Below User.
    DbTeam,
    /// `~/.config/agent-harbor/config.toml`.
    User,
    /// Database workspace layer — below the repository tier.
    DbWorkspace,
    /// `<repo>/.agents/config.toml` (in-tree repo scope).
    Repo,
    /// Database repository layer — higher than the in-tree repo scope.
    DbRepo,
    /// `<repo>/.agents/config.user.toml`.
    RepoUser,
    /// `AH_*` environment variables.
    Env,
    /// Additional file specified via `--config`.
    CliConfig,
    /// Command-line flags (highest precedence).
    Flags,
}

impl Scope {
    /// Whether this scope is one of the database-sourced layers.
    pub fn is_database(self) -> bool {
        matches!(
            self,
            Scope::DbOrg | Scope::DbTeam | Scope::DbWorkspace | Scope::DbRepo
        )
    }
}

/// Provenance information for configuration values
#[derive(Default, Clone, Debug)]
pub struct Provenance {
    /// Maps dotted key paths to the winning scope
    pub winner: BTreeMap<String, Scope>,
    /// Maps dotted key paths to change history [(scope, value)]
    pub changes: BTreeMap<String, Vec<(Scope, J)>>,
    /// Set of dotted key paths that are enforced (pinned by any layer)
    pub enforced: BTreeSet<String>,
    /// Maps a pinned dotted key path to the scope whose pin bound it. Because
    /// masking is applied foundation-upward, this is always the *lowest*
    /// (most foundational) layer that pinned the key.
    pub pinned_by: BTreeMap<String, Scope>,
    /// Maps a dotted key path to the owning database fragment name, when the
    /// winning value came from an injected database layer that carried a
    /// fragment label. Consumed by `ah config <key> --explain`.
    pub fragment: BTreeMap<String, String>,
    /// Maps a pinned dotted key path to the higher-precedence
    /// `(scope, requested value)` overrides that a foundational pin *dropped*
    /// (masked out) during foundation-upward resolution. Populated only for keys
    /// that some lower layer pinned and a higher layer then tried to override
    /// with a differing value. Consumed by `ah config --explain-security` (and
    /// `--explain`) so a would-be override discarded by a pin is visible and
    /// auditable (requested vs effective).
    pub dropped: BTreeMap<String, Vec<(Scope, J)>>,
}

/// Record provenance changes between two JSON configurations
pub fn record_diff(before: &J, after: &J, scope: Scope, out: &mut Provenance, prefix: &str) {
    use serde_json::Value::*;
    match (before, after) {
        (a, b) if a == b => (),
        (Object(ao), Object(bo)) => {
            let mut keys: Vec<&str> = ao.keys().chain(bo.keys()).map(|s| s.as_str()).collect();
            keys.sort();
            keys.dedup();
            for k in keys {
                let pfx = if prefix.is_empty() {
                    k.to_string()
                } else {
                    format!("{prefix}.{k}")
                };
                record_diff(
                    ao.get(k).unwrap_or(&Null),
                    bo.get(k).unwrap_or(&Null),
                    scope,
                    out,
                    &pfx,
                );
            }
        }
        (Array(_), Array(_)) => {
            // Only record array changes if they actually differ
            if before != after {
                out.winner.insert(prefix.to_string(), scope);
                out.changes.entry(prefix.to_string()).or_default().push((scope, after.clone()));
            }
        }
        _ => {
            // Only record scalar/null changes if they actually differ
            if before != after {
                out.winner.insert(prefix.to_string(), scope);
                out.changes.entry(prefix.to_string()).or_default().push((scope, after.clone()));
            }
        }
    }
}
