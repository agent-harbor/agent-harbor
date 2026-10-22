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
/// `BuiltIn < System < DbOrg < DbTeam < WorkspaceFile < User < DbWorkspace < Repo
/// < DbRepo < RepoUser < Env < CliConfig < Flags`.
///
/// [`Scope::BuiltIn`] is the lowest position of all: the defaults Agent
/// Harbor's own built-in assets declare, such as the default enablement of a
/// built-in Extension (`specs/Extensions.md` §"Built-in Extensions"). It is
/// never a file and never a database row; callers inject it as a pre-built
/// layer, so every configured layer above it overrides it and any of them may
/// pin over it.
///
/// The organization tier ([`Scope::DbOrg`]) sits just above `System` — the
/// broadest, most-foundational database tier — and the team tier
/// ([`Scope::DbTeam`]) sits just above it. Team is more specific and so wins the
/// ordinary merge; but because CFG1's universal pins mask foundation-upward, an
/// `org`-tier pin binds the team tier (an org pin cannot be overridden by a team
/// value).
///
/// The workspace file ([`Scope::WorkspaceFile`]) sits **below the User scope and
/// above DB team** (`specs/Workspace-Repositories.md` §"Configuration source and
/// precedence"): committed content shared by everyone who checks the workspace
/// out must not override a developer's own User configuration, and server-side
/// DB workspace values must be able to override it without pins.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Scope {
    /// Defaults declared by Agent Harbor's built-in assets (lowest precedence):
    /// today the default enablement of each built-in Extension resolved from
    /// `ah-lib://extensions/<name>`. Injected by the caller, never loaded from a
    /// file.
    BuiltIn,
    /// `/etc/agent-harbor/config.toml` (machine defaults; the lowest file layer).
    System,
    /// Database **organization** layer — the broadest database tier, just above
    /// System and below the team tier. Higher pin-trust: an org pin binds the
    /// team tier.
    DbOrg,
    /// Database **team** layer — more specific than the org tier and just above
    /// it, subordinate to org pins. Below User.
    DbTeam,
    /// `.agents/workspace.toml` read from the workspace's **one** selected
    /// configuration source (the root checkout, or a dedicated repository at a
    /// pinned revision). Below User, above DB team. Its trust tier is carried
    /// per loaded layer: see [`Provenance::trust_tier`].
    WorkspaceFile,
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
    /// Every scope, in precedence order (lowest first).
    ///
    /// Written out rather than derived so a test sweeping the whole domain does
    /// not depend on the `Ord` it may be checking; a variant missing here fails
    /// [`Scope::policy_tag`]'s and [`Scope::trust_tier`]'s wildcard-free `match`es
    /// no less, but it fails the sweeps that use this list by name.
    pub const ALL: &'static [Scope] = &[
        Scope::BuiltIn,
        Scope::System,
        Scope::DbOrg,
        Scope::DbTeam,
        Scope::WorkspaceFile,
        Scope::User,
        Scope::DbWorkspace,
        Scope::Repo,
        Scope::DbRepo,
        Scope::RepoUser,
        Scope::Env,
        Scope::CliConfig,
        Scope::Flags,
    ];

    /// Whether this scope is one of the database-sourced layers.
    pub fn is_database(self) -> bool {
        matches!(
            self,
            Scope::DbOrg | Scope::DbTeam | Scope::DbWorkspace | Scope::DbRepo
        )
    }

    /// The **base trust tier** this scope carries for security-critical keys
    /// (TPWI M17; `specs/Configuration.md` §"Security-critical keys and the
    /// monotonic policy floor").
    ///
    /// # A base, not the answer, for the workspace file
    ///
    /// For every scope but one this *is* the tier. [`Scope::WorkspaceFile`] is the
    /// exception: its tier belongs to the **revision that was loaded**, not to the
    /// scope (`specs/Workspace-Repositories.md` §"Configuration source and
    /// precedence"). An enrolled source revision carries the configured tier; any
    /// other revision of the same file — a fresh clone that was never enrolled, a
    /// newer commit fetched from the remote, an uncommitted edit — is untrusted. So
    /// the base here is the *untrusted* one, and only a loaded layer that proves it
    /// is the enrolled revision raises it, through
    /// [`crate::workspace_file::WorkspaceFileLayer::trust_tier`] and
    /// [`Provenance::trust_tier`]. Consumers of the floor read the tier from the
    /// provenance, never from here, so a scope-only answer cannot trust a revision
    /// nobody enrolled.
    ///
    /// # Why this is an allow-list and not a deny-list
    ///
    /// The Extras floor used to answer the same question as
    /// `!matches!(scope, Repo | RepoUser)` — two variants denied and **nine
    /// trusted by default**, over an enum that has grown four `Db*` variants since
    /// that predicate was written. A new `Scope` variant was therefore silently
    /// *trusted*, and adding one required no edit at all. This `match` has no
    /// wildcard arm, so a new variant is a **compile error** here until somebody
    /// states its tier.
    ///
    /// # Why the database layers are `Configured` rather than `Untrusted`
    ///
    /// [`Scope::DbRepo`] and [`Scope::DbWorkspace`] are *scoped to* a repository
    /// or workspace, but they are not *authored by* one: they are assembled from
    /// the `ah-local-db` configuration-fragments store by an operator or an org
    /// admin and injected as pre-built layers, so cloning a hostile repository
    /// cannot introduce them. The untrusted input the floor exists to contain is
    /// the in-tree `.agents/config.toml` and `.agents/config.user.toml`, which are
    /// exactly [`Scope::Repo`] and [`Scope::RepoUser`]. And under a third-party
    /// grant the distinction cannot be load-bearing in the relaxing direction
    /// anyway: the enforced grant floor is applied *after* every scope, whatever
    /// its tier.
    pub const fn trust_tier(self) -> ah_config_types::policy_floor::ConfigScopeTier {
        use ah_config_types::policy_floor::ConfigScopeTier as Tier;
        match self {
            // Administratively authored: the machine file, the four database
            // layers, and the user's own config file. The built-in defaults
            // ship with Agent Harbor itself, and their caller resolves the
            // asset overlay chain from trusted layers only (`ah-extensions`
            // `builtin`), so a cloned repository cannot author them.
            Scope::BuiltIn
            | Scope::System
            | Scope::DbOrg
            | Scope::DbTeam
            | Scope::User
            | Scope::DbWorkspace
            | Scope::DbRepo => Tier::Configured,
            // In-tree workspace files — attacker-supplied when a repository is
            // cloned. The workspace file is untrusted until its loaded layer
            // proves it is the enrolled revision (see above).
            Scope::Repo | Scope::RepoUser | Scope::WorkspaceFile => Tier::Untrusted,
            // The invoking user's own per-invocation input.
            Scope::Env | Scope::CliConfig | Scope::Flags => Tier::InvokingUser,
        }
    }

    /// The scope tag the policy floor prints in a diagnostic.
    ///
    /// Matches the spelling `ah config --explain-security` uses, so a refusal from
    /// the floor names the same scope the explain report does.
    pub const fn policy_tag(self) -> &'static str {
        match self {
            Scope::BuiltIn => "built-in",
            Scope::System => "system",
            Scope::DbOrg => "db-org",
            Scope::DbTeam => "db-team",
            Scope::WorkspaceFile => "workspace-file",
            Scope::User => "user",
            Scope::DbWorkspace => "db-workspace",
            Scope::Repo => "repo",
            Scope::DbRepo => "db-repo",
            Scope::RepoUser => "repo-user",
            Scope::Env => "environment",
            Scope::CliConfig => "cli-config",
            Scope::Flags => "command-line",
        }
    }

    /// This scope as a [`ah_config_types::policy_floor::ScopeRef`], at its
    /// **base** tier.
    ///
    /// Use [`Provenance::policy_scope_ref`] for a scope that came out of a resolved
    /// configuration: that one carries the tier of the layer actually loaded.
    pub fn policy_scope_ref(self) -> ah_config_types::policy_floor::ScopeRef {
        ah_config_types::policy_floor::ScopeRef::new(self.policy_tag(), self.trust_tier())
    }
}

#[cfg(test)]
mod scope_tier_tests {
    use super::*;
    use ah_config_types::policy_floor::ConfigScopeTier as Tier;

    /// **The whole `Scope` -> `ConfigScopeTier` mapping, swept, against an
    /// independently transcribed expectation.**
    ///
    /// Census row `CC02` moved `Env`/`CliConfig`/`Flags` from `InvokingUser` to
    /// `Configured` and **survived** the `ah-config-types` +
    /// `ah-extensions` + `config-core` loop. The reason is worth recording: an
    /// exhaustive sweep over all eleven variants already existed, in
    /// `ah_extensions::floor`, and it asserts
    /// `is_trusted_floor_scope` (now `is_trusted_layer`) — a *boolean* that is `true` for both of those
    /// tiers. A sweep over the right domain comparing the wrong property is not
    /// coverage of this mapping, and the crate that owns the mapping had no test at
    /// all.
    ///
    /// The expected column below is transcribed from `specs/Configuration.md`
    /// §"Configuration Layers and Precedence" and from each variant's own doc
    /// comment, not derived from `trust_tier`.
    /// SDS7: `ah_config_types::policy_floor::REPOSITORY_AND_WORKSPACE_SCOPE_TAGS`
    /// names exactly the repository and workspace scopes, which may only
    /// narrow a data-source key. Exhaustive over [`Scope`] by a `match`, so a
    /// new scope must decide whether it is one.
    #[test]
    fn t_the_repository_and_workspace_tags_are_exactly_those_scopes() {
        use ah_config_types::policy_floor::REPOSITORY_AND_WORKSPACE_SCOPE_TAGS as TAGS;
        for scope in Scope::ALL.iter().copied() {
            let repository_or_workspace = match scope {
                Scope::WorkspaceFile
                | Scope::DbWorkspace
                | Scope::Repo
                | Scope::DbRepo
                | Scope::RepoUser => true,
                Scope::BuiltIn
                | Scope::System
                | Scope::DbOrg
                | Scope::DbTeam
                | Scope::User
                | Scope::Env
                | Scope::CliConfig
                | Scope::Flags => false,
            };
            assert_eq!(
                TAGS.contains(&scope.policy_tag()),
                repository_or_workspace,
                "{scope:?}"
            );
        }
        assert_eq!(TAGS.len(), 5);
    }

    #[test]
    fn t_every_scope_variant_maps_to_the_expected_trust_tier() {
        let expected: &[(Scope, Tier)] = &[
            // Shipped with Agent Harbor: the built-in defaults layer.
            (Scope::BuiltIn, Tier::Configured),
            // Administratively authored: the machine file, the four database
            // layers assembled from the `ah-local-db` fragments store, and the
            // user's own config file.
            (Scope::System, Tier::Configured),
            (Scope::DbOrg, Tier::Configured),
            (Scope::DbTeam, Tier::Configured),
            // The workspace file's BASE tier. Its loaded layer may raise it, but
            // only by proving the enrolled revision (see `Provenance::trust_tier`).
            (Scope::WorkspaceFile, Tier::Untrusted),
            (Scope::User, Tier::Configured),
            (Scope::DbWorkspace, Tier::Configured),
            (Scope::DbRepo, Tier::Configured),
            // In-tree workspace files — attacker-supplied when a repository is
            // cloned. These two are the untrusted input the floor exists to
            // contain.
            (Scope::Repo, Tier::Untrusted),
            (Scope::RepoUser, Tier::Untrusted),
            // The invoking user's own per-invocation input. Trusted for the user's
            // own session and NOT trusted to relax a third-party grant.
            (Scope::Env, Tier::InvokingUser),
            (Scope::CliConfig, Tier::InvokingUser),
            (Scope::Flags, Tier::InvokingUser),
        ];
        // `Configuration.md` lists thirteen layers. A fourteenth variant fails
        // this count, and fails `trust_tier`'s wildcard-free `match` at compile
        // time.
        assert_eq!(expected.len(), 13);
        // `Scope::ALL` lists exactly these variants, in precedence order.
        let mut listed: Vec<Scope> = expected.iter().map(|(scope, _)| *scope).collect();
        listed.sort();
        assert_eq!(
            listed,
            Scope::ALL,
            "Scope::ALL must list every variant in order"
        );
        for (scope, tier) in expected {
            assert_eq!(
                scope.trust_tier(),
                *tier,
                "{scope:?} maps to the wrong trust tier"
            );
        }
        // Enumerated rather than counted, so a variant moving between tiers fails
        // by name: seven configured, three untrusted, three invoking-user.
        let by_tier = |want: Tier| {
            expected
                .iter()
                .filter(|(_, tier)| *tier == want)
                .map(|(scope, _)| format!("{scope:?}"))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            by_tier(Tier::Untrusted),
            vec![
                "WorkspaceFile".to_string(),
                "Repo".to_string(),
                "RepoUser".to_string()
            ]
        );
        assert_eq!(
            by_tier(Tier::InvokingUser),
            vec![
                "Env".to_string(),
                "CliConfig".to_string(),
                "Flags".to_string()
            ]
        );
        assert_eq!(by_tier(Tier::Configured).len(), 7);

        // And the tags the floor prints are unique, so two scopes cannot be
        // confused in a refusal diagnostic.
        let mut tags: Vec<&str> = expected.iter().map(|(scope, _)| scope.policy_tag()).collect();
        let before = tags.len();
        tags.sort_unstable();
        tags.dedup();
        assert_eq!(tags.len(), before, "policy_tag must be injective");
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
    /// The trust tier of each layer that was **loaded**, keyed by its scope.
    ///
    /// Recorded by the loader for every layer it merged. It differs from
    /// [`Scope::trust_tier`] only for [`Scope::WorkspaceFile`], whose tier belongs
    /// to the revision loaded rather than to the scope; the loader accepts at most
    /// one workspace-file layer, so one entry per scope is one entry per layer.
    /// Read it through [`Provenance::trust_tier`].
    pub layer_tiers: BTreeMap<Scope, ah_config_types::policy_floor::ConfigScopeTier>,
}

impl Provenance {
    /// The trust tier of the layer this resolution loaded at `scope`.
    ///
    /// Falls back to the scope's base tier for a scope with no loaded layer — a
    /// hand-built provenance in a test, or a history entry for a layer that
    /// recorded none. For [`Scope::WorkspaceFile`] that base is *untrusted*, so the
    /// fallback can never trust a workspace file whose revision nobody checked.
    pub fn trust_tier(&self, scope: Scope) -> ah_config_types::policy_floor::ConfigScopeTier {
        self.layer_tiers.get(&scope).copied().unwrap_or_else(|| scope.trust_tier())
    }

    /// `scope` as a [`ah_config_types::policy_floor::ScopeRef`] carrying the tier of
    /// the layer this resolution actually loaded there.
    ///
    /// This is the form every consumer of the policy floor must use for a scope
    /// read out of [`Provenance::changes`]: [`Scope::policy_scope_ref`] knows only
    /// the base tier.
    pub fn policy_scope_ref(&self, scope: Scope) -> ah_config_types::policy_floor::ScopeRef {
        ah_config_types::policy_floor::ScopeRef::new(scope.policy_tag(), self.trust_tier(scope))
    }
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
