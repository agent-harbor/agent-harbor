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
    /// The invoking account's **managed** file: `AH_MANAGED_CONFIG`, else
    /// `/etc/agent-harbor/users/<account>.toml` (`crate::paths::managed_config_path`).
    /// Written by a deployment tool (NixOS, Home Manager) for one account,
    /// never by `ah`; just above System and below every other layer, so the
    /// user's own file and everything above it still override it.
    Managed,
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
        Scope::Managed,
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
            // The invoking user's own per-invocation input. The managed file
            // is here too: an environment variable can name it, so it can be
            // no more trusted than the environment that chose it.
            Scope::Managed | Scope::Env | Scope::CliConfig | Scope::Flags => Tier::InvokingUser,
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
            Scope::Managed => "managed",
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

    /// What kind of layer this scope is, for key-scope admission
    /// (`ah_config_types::key_scopes`; `specs/Configuration.md` § "The
    /// scopes": a `host` key is admitted from the built-in defaults and the
    /// system, managed and user files, from the reading process's own input
    /// only where declared, and never from a workspace file, a database layer
    /// or a repository's files).
    ///
    /// Wildcard-free, as [`Scope::trust_tier`] is: a new scope is a compile
    /// error here until somebody states which layers it belongs with.
    pub const fn layer_class(self) -> ah_config_types::key_scopes::LayerClass {
        use ah_config_types::key_scopes::LayerClass;
        match self {
            Scope::BuiltIn | Scope::System | Scope::Managed | Scope::User => LayerClass::Host,
            Scope::Env | Scope::CliConfig | Scope::Flags => LayerClass::ProcessInput,
            Scope::DbOrg | Scope::DbTeam => LayerClass::OrganizationDatabase,
            Scope::WorkspaceFile
            | Scope::DbWorkspace
            | Scope::Repo
            | Scope::DbRepo
            | Scope::RepoUser => LayerClass::WorkspaceOrRepository,
        }
    }

    /// The layer at this scope, loaded at `tier`, as a scope refusal names
    /// it: the workspace file with whether its revision is the enrolled one,
    /// every other layer with its tier.
    pub fn layer_label(self, tier: ah_config_types::policy_floor::ConfigScopeTier) -> String {
        use ah_config_types::policy_floor::ConfigScopeTier;
        match (self, tier) {
            (Scope::WorkspaceFile, ConfigScopeTier::Configured) => {
                "workspace-file (enrolled revision)".to_string()
            }
            (Scope::WorkspaceFile, _) => "workspace-file (not the enrolled revision)".to_string(),
            (scope, tier) => format!("{} ({tier})", scope.policy_tag()),
        }
    }
}

#[cfg(test)]
mod scope_tier_tests {
    use super::*;
    use ah_config_types::policy_floor::ConfigScopeTier as Tier;

    /// SDS7: `ah_config_types::policy_floor::REPOSITORY_AND_WORKSPACE_SCOPE_TAGS`
    /// names exactly the repository and workspace scopes, which may only
    /// narrow a data-source key. Exhaustive over [`Scope`] by a `match`, so a
    /// new scope must decide whether it is one.
    #[test]
    #[serial_test::parallel(env)]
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
                | Scope::Managed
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
    #[test]
    #[serial_test::parallel(env)]
    fn t_every_scope_variant_maps_to_the_expected_trust_tier() {
        let expected: &[(Scope, Tier)] = &[
            // Shipped with Agent Harbor: the built-in defaults layer.
            (Scope::BuiltIn, Tier::Configured),
            // Administratively authored: the machine file, the four database
            // layers assembled from the `ah-local-db` fragments store, and the
            // user's own config file.
            (Scope::System, Tier::Configured),
            // A deployment tool's per-account file, which an environment
            // variable may name: no more trusted than that environment.
            (Scope::Managed, Tier::InvokingUser),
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
        // `Configuration.md` lists fourteen layers. A fifteenth variant fails
        // this count, and fails `trust_tier`'s wildcard-free `match` at compile
        // time.
        assert_eq!(expected.len(), 14);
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
        // by name: seven configured, three untrusted, four invoking-user.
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
                "Managed".to_string(),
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

    /// The warning names the key, the layer and the file, shows a character that a
    /// terminal acts on as an escape, and does not say the value.
    #[test]
    fn the_warning_of_an_ignored_value_escapes_its_key_and_file() {
        let refusal = super::ScopeRefusal {
            key: "sudo.a\u{1b}[2Jb".to_string(),
            scope: super::Scope::Repo,
            tier: ah_config_types::policy_floor::ConfigScopeTier::Untrusted,
            key_scope: ah_config_types::key_scopes::KeyScope::Task,
            value: serde_json::json!("made-up-value"),
            origin: Some("/r\u{202e}/config.toml".into()),
            not_from_workspace_or_repository: true,
        };
        let text = refusal.warning();
        let start = "warning: ignoring sudo.a\\u001b[2Jb from the repo (untrusted) layer at \
                     /r\\u202e/config.toml: ";
        assert!(text.starts_with(start), "{text:?}");
        assert!(text.contains(refusal.reason()), "{text:?}");
        assert!(!text.contains("made-up"), "{text:?}");
        assert!(!text.contains(['\u{1b}', '\u{202e}']), "{text:?}");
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
    ///
    /// Keyed by the **leaf** that was dropped: a pin on a table (`enforced =
    /// ["plugin-host"]`) records each value it masked under that table at the
    /// value's own dotted path, so `--explain` of that key finds it.
    pub dropped: BTreeMap<String, Vec<(Scope, J)>>,
    /// The trust tier of each layer that was **loaded**, keyed by its scope.
    ///
    /// Recorded by the loader for every layer it merged. It differs from
    /// [`Scope::trust_tier`] only for [`Scope::WorkspaceFile`], whose tier belongs
    /// to the revision loaded rather than to the scope; the loader accepts at most
    /// one workspace-file layer, so one entry per scope is one entry per layer.
    /// Read it through [`Provenance::trust_tier`].
    pub layer_tiers: BTreeMap<Scope, ah_config_types::policy_floor::ConfigScopeTier>,
    /// Pins a layer declared that the engine did not apply, in resolution
    /// order: an **untrusted** layer's (`repo`, `repo-user`) beyond what it
    /// may pin, and any layer's pin on a key it may not set. See [`PinRefusal`] for the
    /// two reasons and `specs/Configuration.md` §"Non-overridable pins
    /// (generalized)" for the rule.
    pub refused_pins: Vec<RefusedPin>,
    /// Values the loader removed from a layer because the key's scope does
    /// not admit that layer (`ah_config_types::key_scopes`): a daemon-wide key
    /// set in a workspace file, a database layer, a repository's files, or a
    /// process input it does not declare. In resolution order. See
    /// `specs/Configuration.md` § "Enforcement at load".
    pub scope_refusals: Vec<ScopeRefusal>,
}

/// One value a layer set that the loader did not take, because the key's
/// scope does not admit the layer.
#[derive(Clone, Debug, PartialEq)]
pub struct ScopeRefusal {
    /// The dotted key the layer set.
    pub key: String,
    /// The layer's scope.
    pub scope: Scope,
    /// The tier the layer was loaded at (for the workspace file, whether its
    /// revision is the enrolled one).
    pub tier: ah_config_types::policy_floor::ConfigScopeTier,
    /// The key's declared scope.
    pub key_scope: ah_config_types::key_scopes::KeyScope,
    /// The value the layer requested. Reported by `--explain` and
    /// `--explain-security` as they report other values; the loader's
    /// warning never prints it.
    pub value: J,
    /// The file the layer was read from, when it was one.
    pub origin: Option<std::path::PathBuf>,
    /// Whether the key is one that only a workspace or repository layer may not
    /// set (`KeyScopeEntry::not_from_workspace_or_repository`).
    pub not_from_workspace_or_repository: bool,
}

impl ScopeRefusal {
    /// The layer, as `refused:` names it.
    pub fn layer_label(&self) -> String {
        self.scope.layer_label(self.tier)
    }

    /// The loader's warning: the key, the layer and its file, without the value.
    /// The layer chose the key's name, and perhaps the file's.
    pub fn warning(&self) -> String {
        use ah_config_types::branch::visible;
        let key = visible(&self.key);
        let at = self
            .origin
            .as_ref()
            .map(|origin| format!(" at {}", visible(&origin.display().to_string())))
            .unwrap_or_default();
        format!(
            "warning: ignoring {key} from the {} layer{at}: {key} is {} scope, and {}; set it in \
             the user file (`ah config set --scope user`) or the system file",
            self.layer_label(),
            self.key_scope,
            self.reason()
        )
    }

    /// Why the layer may not set the key, without the value.
    pub fn reason(&self) -> &'static str {
        if self.not_from_workspace_or_repository {
            return "it is not read from a workspace or repository layer, enrolled or not";
        }
        match self.scope.layer_class() {
            ah_config_types::key_scopes::LayerClass::ProcessInput => {
                "a daemon-wide key is not read from the environment, --config or command line \
                 unless its declaration admits them"
            }
            _ => "a daemon-wide key is not read from workspace, database or repository layers",
        }
    }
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

/// Why the engine did not apply a pin an untrusted layer declared.
///
/// Only the untrusted tier ([`Scope::trust_tier`] `Untrusted`: a repository's
/// `.agents/config.toml` and `.agents/config.user.toml`) is restricted. A
/// configured or invoking-user layer may pin any dotted path, including one it
/// leaves unset — a system or user file pinning `agent-session-user` at its
/// default is the documented answer to a hostile repository naming an account.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PinRefusal {
    /// The layer sets no value at or beneath the pinned path. A layer may pin
    /// only keys it sets; a repository pinning a key it leaves unset would mask
    /// that key out of every higher layer — the database repository layer,
    /// the environment, `--config` and flags — and so veto their values
    /// without stating one of its own.
    SetsNothing,
    /// The pinned value is, contains, or lies within a security-critical key
    /// (`ah_config_types::policy_floor::SecurityCriticalKey`). Untrusted scopes
    /// may only narrow those keys, and the monotonic floor decides that from
    /// every scope's request; a pin would mask a stricter request from a
    /// higher layer before the floor could see it.
    SecurityCritical,
    /// The pinned value is a setting of `[sandbox]` or of a sandbox profile. An
    /// untrusted layer may only tighten those, and the sandbox profile resolver
    /// decides that from every layer's value.
    SandboxSetting,
    /// The pinned path is, or contains, a key the pinning layer
    /// may not set (`ah_config_types::key_scopes`). A workspace, database or
    /// repository layer cannot set such a key, so it cannot pin it either:
    /// a pin would mask the user's own value out of the merge
    /// (`specs/Configuration.md` § "Enforcement at load", step 2). Recorded
    /// for any layer, trusted or not.
    OutOfScope,
}

/// One pin a layer declared that the engine did not apply.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RefusedPin {
    /// The refused dotted path: the declared entry for
    /// [`PinRefusal::SetsNothing`], the set leaf for
    /// [`PinRefusal::SecurityCritical`] and [`PinRefusal::SandboxSetting`].
    pub key: String,
    /// The scope that declared it.
    pub scope: Scope,
    /// Why it was not applied.
    pub reason: PinRefusal,
}

impl PinRefusal {
    /// A short, value-free explanation for `--explain`.
    pub const fn describe(self) -> &'static str {
        match self {
            PinRefusal::SetsNothing => {
                "the layer sets no value there, and an untrusted layer may pin only keys it sets"
            }
            PinRefusal::SecurityCritical => {
                "it is a security-critical key, which an untrusted layer may narrow but not pin"
            }
            PinRefusal::SandboxSetting => {
                "it is a sandbox setting, which an untrusted layer may tighten but not pin"
            }
            PinRefusal::OutOfScope => {
                "it is, or contains, a key this layer may not set, so it may not pin it"
            }
        }
    }
}

/// Whether the dotted path `pin` names `key` itself or a table containing it.
pub fn path_covers(pin: &str, key: &str) -> bool {
    key.strip_prefix(pin)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

impl Provenance {
    /// The pin that binds `key`: a pin on `key` itself or on a table that
    /// contains it, as `(pinned path, pinning scope)`. When several apply, the
    /// most foundational scope is the one that bound it (masking runs
    /// foundation-upward); ties go to the shorter path.
    pub fn pin_covering(&self, key: &str) -> Option<(&str, Scope)> {
        self.pinned_by
            .iter()
            .filter(|(pin, scope)| path_covers(pin, key) && pin_binds(**scope, key))
            .min_by_key(|(pin, scope)| (**scope, pin.len()))
            .map(|(pin, scope)| (pin.as_str(), *scope))
    }

    /// The pin that makes a write of `key` into the `target` scope ineffective,
    /// as `(pinned path, pinning scope)`: a pin bound by a scope **below**
    /// `target` (masking runs foundation-upward, so only such a pin masks the
    /// target's value out of the merge) on `key` itself, on a table containing
    /// it, or on a key inside it (writing or deleting a table rewrites what is
    /// pinned beneath it). A pin bound by `target` itself or by a scope above it
    /// does not mask a `target` value, so it is not returned. When several
    /// apply, the most foundational scope wins; ties go to the shorter path.
    ///
    /// The write surfaces (`ah config set`, `ah config <key> --delete`, the
    /// `ah server remote-tasks` toggle) refuse with this pin rather than report
    /// success for a value the merge would discard (`specs/Configuration.md`
    /// §"Admin-enforced values").
    pub fn pin_refusing_write(&self, key: &str, target: Scope) -> Option<(&str, Scope)> {
        self.pinned_by
            .iter()
            .filter(|(pin, scope)| {
                **scope < target
                    && (path_covers(pin, key) || path_covers(key, pin))
                    && pin_binds(**scope, key)
            })
            .min_by_key(|(pin, scope)| (**scope, pin.len()))
            .map(|(pin, scope)| (pin.as_str(), *scope))
    }

    /// [`Provenance::pin_refusing_write`] as the refusal every configuration
    /// writer reports: `Err` names the key, the target scope, the pinning scope
    /// and the pinned path, and never a value.
    ///
    /// `ah config set|delete`, `ah server remote-tasks`, `ah onboard`, the REST
    /// onboarding endpoint, `ah servers add|remove`, `ah extensions
    /// add|remove|enable|disable`, the background process's always-on switch
    /// and the TUI settings dialog all check a write
    /// here before making it (`specs/Configuration.md` §"Admin-enforced
    /// values"), so no writer reports success for a value the merge discards.
    pub fn refuse_pinned_write(
        &self,
        verb: &'static str,
        key: &str,
        target: Scope,
    ) -> Result<(), PinnedWrite> {
        match self.pin_refusing_write(key, target) {
            Some((pinned, pin_scope)) => Err(PinnedWrite {
                verb,
                key: key.to_owned(),
                target,
                pinned: pinned.to_owned(),
                pin_scope,
            }),
            None => Ok(()),
        }
    }

    /// The refused pins that concern `key`: declared on `key` itself or on a
    /// table containing it.
    pub fn refused_pins_for<'a>(&'a self, key: &'a str) -> impl Iterator<Item = &'a RefusedPin> {
        self.refused_pins.iter().filter(move |refused| path_covers(&refused.key, key))
    }

    /// The scope refusals that concern `key`: of `key` itself or of a key
    /// inside it.
    pub fn scope_refusals_for<'a>(
        &'a self,
        key: &'a str,
    ) -> impl Iterator<Item = &'a ScopeRefusal> {
        self.scope_refusals.iter().filter(move |refusal| path_covers(key, &refusal.key))
    }

    /// How many values the loader refused from the layer at `scope` because
    /// of their keys' scopes (`ah config --explain`).
    pub fn scope_refusal_count(&self, scope: Scope) -> usize {
        self.scope_refusals.iter().filter(|refusal| refusal.scope == scope).count()
    }
}

/// Whether a pin declared by the layer at `scope` binds `key`: always, unless
/// `key` is one that layer may not set (the loader exempts such
/// a key from the masking of a pin on a table containing it).
pub fn pin_binds(scope: Scope, key: &str) -> bool {
    ah_config_types::key_scopes::admits(key, scope.layer_class())
}

/// A configuration write refused because a pin bound below the target scope
/// covers the written path ([`Provenance::refuse_pinned_write`]).
///
/// The message names the key, the target scope, the pinning scope and the
/// pinned path — never a value, which may be a secret.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error(
    "Cannot {verb} '{key}' in {} scope: it is enforced by the {} scope's pin on '{pinned}', \
     which a {} value cannot override",
    .target.policy_tag(),
    .pin_scope.policy_tag(),
    .target.policy_tag()
)]
pub struct PinnedWrite {
    /// What the writer was doing (`set`, `delete`, `change`, …).
    pub verb: &'static str,
    /// The dotted key the writer meant to write, as the loader reads it.
    pub key: String,
    /// The scope the write was for.
    pub target: Scope,
    /// The pinned dotted path that covers `key`.
    pub pinned: String,
    /// The scope that bound the pin.
    pub pin_scope: Scope,
}

/// The dotted key a value written at `file_key` in a configuration **file** is
/// read as.
///
/// The loader hoists every key of a file's `[general]` table to the root
/// (`loader::flatten_general_section`), so `general.multiplexer` in a file is
/// the key `multiplexer` — and a pin on `multiplexer` binds it. A writer that
/// writes under `[general]` checks the pin of the key this returns.
pub fn loaded_key(file_key: &str) -> &str {
    file_key.strip_prefix("general.").unwrap_or(file_key)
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
