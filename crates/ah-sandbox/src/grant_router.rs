// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **grant-router gate**: exact-match, fail-closed, and the only producer of the
//! capability a third-party grant needs before it may run natively.
//!
//! Specified by [`specs/Sandbox-Profiles.md`](../../../specs/Sandbox-Profiles.md) under
//! "Grant-router gate (exact-match, fail-closed)"; TPWI M19's *"A platform whose
//! artifact is absent or failing **disables native third-party routing there**"*
//! deliverable.
//!
//! # Fail-closed is a type, not a default
//!
//! The deliverable's last clause is the hard one: *"the grant falls back to a stronger
//! executor or is refused, **never silently downgraded**."* A `bool` return, or an
//! `Option<Profile>` with a `None` meaning "use the ordinary local sandbox", is one
//! forgotten `unwrap_or_default` away from exactly the downgrade the clause forbids.
//!
//! So the gate's success value is [`NativeRoutingWitness`] — private field, no public
//! constructor, no `Default`, not `Clone`, not `Copy` — and [`RoutingDecision`] has
//! **no variant that runs natively without one**. A silent downgrade is not refused at
//! run time; it has no representation. The same pattern M18 used for
//! `IsolatedBrokerWitness`, applied one layer out.
//!
//! # The domain is closed, so it gets both tools a closed domain gets
//!
//! `(ConformanceOs, ProfileSelection, GenericProfile)` are finite and the router matches
//! on them exactly. The standard's rule for a closed domain is an exhaustive sweep
//! **and** a compiler refusal, so every table here is driven from an `ALL` compared
//! against an exhaustive `match`: a variant added without a rule does not compile, and a
//! *verdict* changed without a fixture is caught by the sweep. Boundaries are the
//! compiler's problem and verdicts are the sweep's, and a design needs both halves.
//!
//! # Two numeric bounds with deliberately opposite inclusivity
//!
//! The spec says **non-expired (`now < expires_at`)**, so the boundary instant
//! `now == expires_at` is **expired**. Staleness is the other way round: an age exactly
//! equal to the configured maximum is **not** stale, because a maximum is a value the
//! age may take. Both are pinned by fixtures assembled *from* the bound rather than from
//! a literal somebody computed once — M13 shipped a 77-row census and still had
//! `>` → `>=` survive on a size ceiling, because every fixture sat far from the bound.

use std::collections::BTreeMap;
use std::fmt;

use crate::conformance::{
    AcceptedSuite, ConformanceOs, ConformanceResult, DemonstratedDenial, IsolationMechanism,
    SignatureRefusal, THIRD_PARTY_PROFILE_NAME, THIRD_PARTY_PROFILE_V2_VERSION, ThirdPartyProfile,
    UnixMillis, UnverifiedArtifact, VerifiedArtifact,
};

// ---------------------------------------------------------------------------
// What was asked for
// ---------------------------------------------------------------------------

/// A generic, predefined sandbox profile type.
///
/// Every one of these is **explicitly rejected** for a third-party grant unless the
/// operator has aliased it to the named third-party profile: the spec's reason is that
/// they *"permit host-home mounts, ambient network, or ptrace and are therefore not a
/// sufficient boundary for untrusted-site-driven prompts."*
///
/// They are representable for the same reason [`IsolationMechanism::WindowsJobObjectOnly`]
/// is: a selection that occurs in the field needs a name, or its refusal reads as a
/// parse error.
///
/// The set is the sandbox **kind** set (`specs/Sandbox-Profiles.md` § Sandbox kinds):
/// `devcontainer` replaced `container`, and `firejail` is gone because no kind wraps
/// an external sandbox tool (SBP-AREQ6). SBP-M2 aligned the two.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub enum GenericProfile {
    /// The platform's native sandbox.
    Local,
    /// An OCI dev container.
    Devcontainer,
    /// A virtual machine.
    Vm,
    /// Run directly on the host.
    Disabled,
}

impl GenericProfile {
    /// Every generic profile, in declaration order.
    pub const ALL: &'static [Self] = &[Self::Local, Self::Devcontainer, Self::Vm, Self::Disabled];

    /// The three the spec names as explicitly rejected, transcribed from its prose
    /// rather than derived from [`Self::ALL`].
    ///
    /// The distinction is not decorative: `vm` is rejected too — by the general rule
    /// that *any* generic selection needs an alias — but only these three are called
    /// out, and a reader of the spec should find the same three here.
    pub const NAMED_BY_THE_SPEC: &'static [Self] =
        &[Self::Local, Self::Devcontainer, Self::Disabled];

    /// The stable identifier, as it is spelled in configuration.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Devcontainer => "devcontainer",
            Self::Vm => "vm",
            Self::Disabled => "disabled",
        }
    }

    /// Parse a configured profile name.
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|p| p.id() == id)
    }
}

impl fmt::Display for GenericProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// What the confinement is to run under.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProfileSelection {
    /// The named, versioned third-party profile `third_party_native_minimal_v1`: the
    /// profile of every session under a third-party grant.
    ThirdPartyNativeMinimal {
        /// The version asked for. Matched **exactly** against the artifact's
        /// `profile_version`.
        version: String,
    },
    /// `third_party_native_minimal_v2`, for the confinement of an approved department
    /// SaaS connector call only.
    ///
    /// Carries an [`ApprovedConnectorCallSelection`], which has no public constructor:
    /// the only producer is [`select_third_party_confinement`] for a
    /// [`ConfinementSubject::ApprovedConnectorCall`] that binds a connector credential.
    /// So no configuration value, and no caller choosing for a session, can ask for
    /// `_v2` (`specs/Sandbox-Profiles.md` § "Named, versioned confinement profiles", the
    /// M8 note: "nothing in configuration selects `_v2`").
    ThirdPartyNativeMinimalV2(ApprovedConnectorCallSelection),
    /// A generic profile type. Rejected unless aliased.
    Generic(GenericProfile),
}

/// The `_v2` selection, which only the grant router's own rule produces.
///
/// Private fields and no public constructor, for the same reason
/// [`NativeRoutingWitness`] has them: "`_v2` only for an approved connector call's
/// confinement" is then a statement about which values exist rather than about which
/// callers remembered the rule. Unlike the witness it is `Clone`, because it is a
/// request that still has to pass the gate, not a capability.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApprovedConnectorCallSelection {
    /// The `_v2` version this build implements; matched exactly against the artifact.
    version: String,
    /// Private, unit-valued: blocks struct-literal construction outside this module.
    _sealed: (),
}

impl ApprovedConnectorCallSelection {
    /// The `_v2` version the gate will match against the artifact's `profile_version`.
    pub fn version(&self) -> &str {
        &self.version
    }
}

/// Whose confinement the grant router is choosing a profile for, under a third-party
/// grant.
///
/// The router's rule (`specs/Sandbox-Profiles.md` § "Named, versioned confinement
/// profiles", the M8 note; TPWI § "Department SaaS connector hosts through the
/// out-of-uid broker", rule 7) is a function of exactly two facts, both carried here:
/// whether the confinement is an approved call's, and whether the session's frozen
/// binding list is empty. Never of the session's configuration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfinementSubject {
    /// The third-party-grant session itself: its agent, its tools and its connector MCP
    /// servers. Always `_v1`, whatever connectors the session enables, so none of them
    /// reaches the connector listener.
    Session,
    /// The confinement of one approved department SaaS connector call of a
    /// third-party-grant session.
    ApprovedConnectorCall {
        /// The number of entries in the session's frozen binding list (TPWI rule 5),
        /// as the REST server's own record of the session holds it.
        frozen_binding_count: usize,
    },
}

impl ConfinementSubject {
    /// Whether this subject, and only this subject, gets `_v2`: an approved call of a
    /// session whose frozen binding list is not empty.
    ///
    /// An approved call of a session that binds **no** connector credential gets `_v1`:
    /// with no binding the connector broker service holds no table for it, so the
    /// listener has nothing to serve it, and the rule grants `_v2` "only" to the
    /// credential-binding case.
    pub const fn needs_the_connector_listener(self) -> bool {
        match self {
            Self::Session => false,
            Self::ApprovedConnectorCall {
                frozen_binding_count,
            } => frozen_binding_count > 0,
        }
    }

    /// The profile the router's rule selects for this subject.
    pub const fn profile(self) -> ThirdPartyProfile {
        if self.needs_the_connector_listener() {
            ThirdPartyProfile::MinimalV2
        } else {
            ThirdPartyProfile::MinimalV1
        }
    }
}

/// The grant router's rule choosing between `third_party_native_minimal_v1` and
/// `third_party_native_minimal_v2` for a confinement under a third-party grant.
///
/// `_v2` for the confinement of an approved connector call whose session binds at least
/// one connector credential, and `_v1` for everything else, every third-party-grant
/// session itself included. This is the **only** producer of
/// [`ProfileSelection::ThirdPartyNativeMinimalV2`]. Either selection must still pass
/// [`gate_native_routing`] with a matching artifact of its own profile.
pub fn select_third_party_confinement(subject: ConfinementSubject) -> ProfileSelection {
    match subject.profile() {
        ThirdPartyProfile::MinimalV1 => ProfileSelection::ThirdPartyNativeMinimal {
            version: crate::conformance::THIRD_PARTY_PROFILE_VERSION.to_string(),
        },
        ThirdPartyProfile::MinimalV2 => {
            ProfileSelection::ThirdPartyNativeMinimalV2(ApprovedConnectorCallSelection {
                version: THIRD_PARTY_PROFILE_V2_VERSION.to_string(),
                _sealed: (),
            })
        }
    }
}

impl ProfileSelection {
    /// Resolve a configured `sandbox.profile` string.
    ///
    /// The named profile carries no version in configuration, so it resolves to the
    /// version this build implements — which the gate then matches against the artifact.
    /// A name that is neither the third-party profile nor a generic type is `None`:
    /// an unknown profile is not a defaultable value.
    ///
    /// `third_party_native_minimal_v2` is `None` here too, deliberately: configuration
    /// never selects `_v2` (`specs/Sandbox-Profiles.md`, the M8 note); only
    /// [`select_third_party_confinement`] does, for an approved connector call.
    pub fn from_profile_name(name: &str) -> Option<Self> {
        if name == THIRD_PARTY_PROFILE_NAME {
            return Some(Self::ThirdPartyNativeMinimal {
                version: crate::conformance::THIRD_PARTY_PROFILE_VERSION.to_string(),
            });
        }
        GenericProfile::from_id(name).map(Self::Generic)
    }
}

/// An operator's declaration that a generic profile name resolves to the named,
/// versioned third-party profile.
///
/// The spec's escape hatch, and the standard's rule about escape hatches applies in
/// full: *an escape hatch that can override a control is a procedure for defeating it.*
/// So an alias does **not** bypass the gate — it only re-points the *selection*, after
/// which every one of the five conditions still runs. An alias to a failing, expired or
/// mis-signed artifact is still refused, and there is a fixture for each.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GenericProfileAlias {
    /// The third-party profile version the generic name resolves to.
    pub profile_version: String,
}

// ---------------------------------------------------------------------------
// What the router knows about the host
// ---------------------------------------------------------------------------

/// The facts about the host the router is about to run on.
///
/// Every field is an **observation**, not a request. `os` and `kernel_build` come from
/// the running kernel and `deployed_sandbox_impl_digest` from the binary actually
/// installed. The companion to census axis 5 is *a field populated by a constant
/// satisfies a type without satisfying a requirement*, and a `HostFacts` whose
/// `kernel_build` was copied out of the artifact would make condition 2 vacuous — the
/// exact defect M10 paid for when a freshness check was handed the value's own
/// timestamp as `now`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostFacts {
    /// The OS the router is running on.
    pub os: ConformanceOs,
    /// The exact kernel/OS build string, read from the running system.
    pub kernel_build: String,
    /// The digest of the sandbox implementation actually deployed here.
    pub deployed_sandbox_impl_digest: String,
}

impl HostFacts {
    /// Read the host's OS and kernel build from the running system.
    ///
    /// `None` when the OS is not one the profile has an implementation for, which is a
    /// refusal and not a default.
    pub fn from_running_system(deployed_sandbox_impl_digest: impl Into<String>) -> Option<Self> {
        Some(Self {
            os: ConformanceOs::host()?,
            kernel_build: running_kernel_build()?,
            deployed_sandbox_impl_digest: deployed_sandbox_impl_digest.into(),
        })
    }
}

/// The running kernel's release string.
///
/// On Linux this is `uname -r`, read from `/proc/sys/kernel/osrelease` rather than by
/// shelling out: a `Command` in the gate's own path is a dependency on `PATH`, and the
/// gate must work in a context where `PATH` is part of what is being confined.
pub fn running_kernel_build() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/sys/kernel/osrelease")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

// ---------------------------------------------------------------------------
// The operator's policy
// ---------------------------------------------------------------------------

/// The operator's gate configuration: keys, accepted suites, aliases, and the staleness
/// maximum.
#[derive(Clone, Debug)]
pub struct GrantRouterPolicy {
    /// The conformance signing keys.
    pub trust_root: crate::conformance::ConformanceTrustRoot,
    /// The accepted-suite list, keyed by `test_suite_digest`.
    pub accepted_suites: BTreeMap<String, AcceptedSuite>,
    /// The configured maximum artifact age, in milliseconds.
    pub max_artifact_age_millis: i64,
    /// Generic-profile aliases.
    pub profile_aliases: BTreeMap<GenericProfile, GenericProfileAlias>,
    /// The stronger executors available to fall back to, in preference order.
    ///
    /// Empty means there is nowhere stronger to go, and the gate then **refuses** rather
    /// than running natively. That is the fail-closed direction, and it is the one a
    /// `Vec` makes easy to get wrong — hence [`RoutingDecision`] has no variant that
    /// could express the other choice.
    pub fallbacks: Vec<StrongerExecutor>,
}

impl GrantRouterPolicy {
    /// A policy with no keys, no suites, no aliases and nowhere to fall back to.
    ///
    /// Deliberately **not** a `Default` impl: `Default` is what a caller reaches for
    /// without deciding, and a trust root reached for without deciding is empty, which
    /// refuses everything. A named constructor makes the emptiness a choice somebody
    /// made. The gate-proof pattern says no `Default` on a security type, and this is
    /// the configuration half of one.
    pub fn empty() -> Self {
        Self {
            trust_root: crate::conformance::ConformanceTrustRoot::new(),
            accepted_suites: BTreeMap::new(),
            max_artifact_age_millis: 0,
            profile_aliases: BTreeMap::new(),
            fallbacks: Vec::new(),
        }
    }

    /// Add an accepted suite, keyed by its own digest.
    pub fn accepting(mut self, suite: AcceptedSuite) -> Self {
        self.accepted_suites.insert(suite.test_suite_digest.clone(), suite);
        self
    }

    /// Alias a generic profile to the named third-party profile.
    pub fn aliasing(mut self, generic: GenericProfile, alias: GenericProfileAlias) -> Self {
        self.profile_aliases.insert(generic, alias);
        self
    }
}

/// An executor whose isolation is at least as strong as `third_party_native_minimal_v1`.
///
/// Closed, and **there is no `Native` member**. The invariant of the type is that every
/// member is a *stronger* boundary than a native host process, because a fallback list
/// containing the thing you are falling back *from* is a downgrade wearing a fallback's
/// name. That is the clause the milestone's deliverable spends its last three words on.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub enum StrongerExecutor {
    /// A locked-down microVM on this host.
    LocalMicroVm,
    /// The operator's own remote execution plane.
    RemoteOperatorPlane,
}

impl StrongerExecutor {
    /// Every stronger executor, in preference order.
    pub const ALL: &'static [Self] = &[Self::LocalMicroVm, Self::RemoteOperatorPlane];

    /// The stable identifier.
    pub const fn id(self) -> &'static str {
        match self {
            Self::LocalMicroVm => "local-micro-vm",
            Self::RemoteOperatorPlane => "remote-operator-plane",
        }
    }
}

impl fmt::Display for StrongerExecutor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

// ---------------------------------------------------------------------------
// The capability, and the decision
// ---------------------------------------------------------------------------

/// Proof that the grant-router gate admitted a third-party grant to native execution.
///
/// Private fields, no public constructor, no `Default`, not `Clone`, not `Copy`. The
/// only producer is [`gate_native_routing`]. A caller that wants to launch natively must
/// hold one, so "native third-party routing is disabled on a platform whose artifact is
/// absent or failing" is a statement about which values exist rather than about which
/// branch a reviewer remembered to write.
#[derive(Debug)]
pub struct NativeRoutingWitness {
    os: ConformanceOs,
    kernel_build: String,
    profile: ThirdPartyProfile,
    profile_version: String,
    mechanism: IsolationMechanism,
    /// Private, unit-valued: blocks struct-literal construction from any other module
    /// or crate.
    _sealed: (),
}

impl NativeRoutingWitness {
    /// The OS the gate matched on.
    pub const fn os(&self) -> ConformanceOs {
        self.os
    }

    /// The kernel build the gate matched on.
    pub fn kernel_build(&self) -> &str {
        &self.kernel_build
    }

    /// The named profile the gate matched on. A launcher applying the confinement must
    /// apply exactly this profile: a `_v2` witness for an approved call's confinement, a
    /// `_v1` witness for a session's.
    pub const fn profile(&self) -> ThirdPartyProfile {
        self.profile
    }

    /// The profile version the gate matched on.
    pub fn profile_version(&self) -> &str {
        &self.profile_version
    }

    /// The structural isolation mechanism the accepted suite exercised.
    ///
    /// Always a mechanism for which
    /// [`IsolationMechanism::is_structural_boundary`] is `true` — the gate refuses
    /// otherwise, and a test asserts the invariant over the whole closed domain rather
    /// than trusting this sentence.
    pub const fn mechanism(&self) -> IsolationMechanism {
        self.mechanism
    }
}

/// What the router decided.
///
/// Three variants, and the one that is **missing** is the point: there is no
/// `RunNativeWithoutAWitness`, no `Downgrade`, and no `Native(Option<Witness>)`. The
/// deliverable's *"never silently downgraded"* is expressed by the absence of a variant,
/// which is a stronger guarantee than a check, because a check can be deleted and a
/// variant that does not exist cannot be constructed.
#[derive(Debug)]
pub enum RoutingDecision {
    /// Run natively under the named profile. Carries the capability.
    Native(NativeRoutingWitness),
    /// The gate refused; route to a stronger executor instead.
    FallBack {
        /// Why native routing was refused. Carried, not swallowed: an operator must be
        /// able to see which condition failed even on the path that succeeded in going
        /// somewhere else.
        refusal: GateRefusal,
        /// Where the session goes instead.
        executor: StrongerExecutor,
    },
    /// The gate refused and there is nowhere stronger to go.
    Refuse {
        /// Why.
        refusal: GateRefusal,
    },
}

impl RoutingDecision {
    /// Whether this decision routes to native execution.
    pub const fn is_native(&self) -> bool {
        matches!(self, Self::Native(_))
    }

    /// The refusal, on the two paths that have one.
    pub const fn refusal(&self) -> Option<&GateRefusal> {
        match self {
            Self::Native(_) => None,
            Self::FallBack { refusal, .. } | Self::Refuse { refusal } => Some(refusal),
        }
    }
}

// ---------------------------------------------------------------------------
// Refusals
// ---------------------------------------------------------------------------

/// Why the grant-router gate refused native routing.
///
/// A closed set with stable ids. The sweep in `tests/` drives [`Self::ALL_IDS`], so an
/// arm added without a fixture shows up as a length mismatch rather than as silence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GateRefusal {
    /// No artifact was supplied for this host.
    ArtifactAbsent,
    /// The host's OS is not one the profile has an implementation for.
    HostOsUnknown,
    /// A generic profile was selected and the operator has not aliased it.
    GenericProfileNotAliased {
        /// What was selected.
        requested: GenericProfile,
    },
    /// The signature stage refused. Wraps the signature refusal rather than flattening
    /// it, so the two stages stay distinguishable: a refusal credited to the wrong stage
    /// is a false claim about which check is load-bearing.
    Signature(SignatureRefusal),
    /// `profile_name` is not the name of the selected third-party profile.
    ProfileNameMismatch {
        /// The only name the gate accepts for this selection: `_v1`'s for a session (or
        /// an aliased generic profile), `_v2`'s for an approved connector call.
        expected: &'static str,
        /// What the artifact said.
        found: String,
    },
    /// `profile_version` is not the version asked for.
    ProfileVersionMismatch {
        /// The version the selection asked for.
        expected: String,
        /// What the artifact said.
        found: String,
    },
    /// `os` is not the host's OS.
    OsMismatch {
        /// The host's OS.
        host: ConformanceOs,
        /// What the artifact said.
        found: ConformanceOs,
    },
    /// `kernel_build` is not the host's kernel build.
    KernelBuildMismatch {
        /// The host's kernel build.
        host: String,
        /// What the artifact said.
        found: String,
    },
    /// `result` is not `pass`.
    ResultNotPass,
    /// A timestamp field is not RFC 3339.
    TimestampUnparseable {
        /// Which field.
        field: &'static str,
        /// Its value.
        value: String,
    },
    /// `now >= expires_at`. The router treats this as **absent**; see
    /// [`Self::is_treated_as_absent`].
    Expired {
        /// The horizon.
        expires_at: UnixMillis,
        /// The instant the gate ran at.
        now: UnixMillis,
    },
    /// `produced_at` is in the future, so the artifact's age is negative and the
    /// staleness rule cannot bound it.
    ///
    /// Its own arm rather than folded into staleness, because an artifact dated in the
    /// future is *never* stale under `age > max`, so folding the two would leave the
    /// most hostile input the one the check cannot reach.
    ProducedInTheFuture {
        /// The claimed production instant.
        produced_at: UnixMillis,
        /// The instant the gate ran at.
        now: UnixMillis,
    },
    /// The artifact is older than the configured maximum age.
    StaleBeyondMaxAge {
        /// The measured age.
        age_millis: i64,
        /// The configured maximum.
        max_age_millis: i64,
    },
    /// `test_suite_digest` is not on the operator's accepted-suite list.
    TestSuiteNotAccepted {
        /// The digest the artifact named.
        digest: String,
    },
    /// The accepted suite does not demonstrate every required denial.
    SuiteLacksRequiredDenials {
        /// The digest.
        digest: String,
        /// Which required denials are missing, in declaration order.
        missing: Vec<DemonstratedDenial>,
    },
    /// The suite's mechanism is not a structural boundary. On Windows this is what a
    /// job-object-only configuration hits.
    MechanismIsNotAStructuralBoundary {
        /// The mechanism.
        mechanism: IsolationMechanism,
    },
    /// The suite's mechanism cannot be deployed on this OS.
    MechanismNotPermittedOnOs {
        /// The mechanism.
        mechanism: IsolationMechanism,
        /// The OS.
        os: ConformanceOs,
    },
    /// The artifact describes a different implementation from the one deployed here.
    SandboxImplDigestMismatch {
        /// What is installed.
        deployed: String,
        /// What the artifact attests to.
        attested: String,
    },
}

impl GateRefusal {
    /// The stable, greppable identifier.
    pub fn id(&self) -> &'static str {
        match self {
            Self::ArtifactAbsent => "third_party_native_conformance_artifact_absent",
            Self::HostOsUnknown => "third_party_native_host_os_unknown",
            Self::GenericProfileNotAliased { .. } => "third_party_native_generic_profile_rejected",
            // Delegates, so the signature stage's own four ids stay visible rather than
            // collapsing into one. Asserting a refusal at the wrong stage is how a stage
            // ends up with no coverage while looking covered.
            Self::Signature(inner) => inner.id(),
            Self::ProfileNameMismatch { .. } => "third_party_native_profile_name_mismatch",
            Self::ProfileVersionMismatch { .. } => "third_party_native_profile_version_mismatch",
            Self::OsMismatch { .. } => "third_party_native_os_mismatch",
            Self::KernelBuildMismatch { .. } => "third_party_native_kernel_build_mismatch",
            Self::ResultNotPass => "third_party_native_conformance_result_not_pass",
            Self::TimestampUnparseable { .. } => "third_party_native_timestamp_unparseable",
            Self::Expired { .. } => "third_party_native_conformance_artifact_expired",
            Self::ProducedInTheFuture { .. } => {
                "third_party_native_artifact_produced_in_the_future"
            }
            Self::StaleBeyondMaxAge { .. } => "third_party_native_conformance_artifact_stale",
            Self::TestSuiteNotAccepted { .. } => "third_party_native_test_suite_not_accepted",
            Self::SuiteLacksRequiredDenials { .. } => {
                "third_party_native_suite_lacks_required_denials"
            }
            Self::MechanismIsNotAStructuralBoundary { .. } => {
                "third_party_native_mechanism_is_not_a_structural_boundary"
            }
            Self::MechanismNotPermittedOnOs { .. } => {
                "third_party_native_mechanism_not_permitted_on_os"
            }
            Self::SandboxImplDigestMismatch { .. } => {
                "third_party_native_sandbox_impl_digest_mismatch"
            }
        }
    }

    /// Every refusal id this module itself produces, in declaration order.
    ///
    /// The signature stage's ids are **not** listed here: they belong to
    /// [`SignatureRefusal::ALL_IDS`], and duplicating them would be a second
    /// declaration to keep in step. A test reconciles the two lists.
    pub const OWN_IDS: &'static [&'static str] = &[
        "third_party_native_conformance_artifact_absent",
        "third_party_native_host_os_unknown",
        "third_party_native_generic_profile_rejected",
        "third_party_native_profile_name_mismatch",
        "third_party_native_profile_version_mismatch",
        "third_party_native_os_mismatch",
        "third_party_native_kernel_build_mismatch",
        "third_party_native_conformance_result_not_pass",
        "third_party_native_timestamp_unparseable",
        "third_party_native_conformance_artifact_expired",
        "third_party_native_artifact_produced_in_the_future",
        "third_party_native_conformance_artifact_stale",
        "third_party_native_test_suite_not_accepted",
        "third_party_native_suite_lacks_required_denials",
        "third_party_native_mechanism_is_not_a_structural_boundary",
        "third_party_native_mechanism_not_permitted_on_os",
        "third_party_native_sandbox_impl_digest_mismatch",
    ];

    /// Whether the spec's *"the router treats an expired artifact as absent"* applies.
    ///
    /// Expiry gets its **own refusal kind** so an operator can tell a stale artifact
    /// from a missing one — those are different operator actions — while this predicate
    /// carries the spec's equivalence. The routing *consequence* of the two must be
    /// identical, and a test asserts that by comparing the decisions rather than by
    /// reading this method.
    pub const fn is_treated_as_absent(&self) -> bool {
        matches!(self, Self::ArtifactAbsent | Self::Expired { .. })
    }
}

impl fmt::Display for GateRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let id = self.id();
        match self {
            Self::ArtifactAbsent => write!(
                f,
                "{id}: no conformance artifact for this host, so native third-party routing is \
                 disabled on this platform"
            ),
            Self::HostOsUnknown => write!(
                f,
                "{id}: this OS has no third_party_native_minimal_v1 implementation"
            ),
            Self::GenericProfileNotAliased { requested } => write!(
                f,
                "{id}: the generic `{requested}` profile is not a sufficient boundary for a \
                 third-party grant and is not aliased to a passing \
                 {THIRD_PARTY_PROFILE_NAME} artifact"
            ),
            Self::Signature(inner) => write!(f, "{inner}"),
            Self::ProfileNameMismatch { expected, found } => write!(
                f,
                "{id}: the artifact is about profile `{found}`, not `{expected}`"
            ),
            Self::ProfileVersionMismatch { expected, found } => write!(
                f,
                "{id}: the artifact is about profile version `{found}`, not `{expected}`"
            ),
            Self::OsMismatch { host, found } => write!(
                f,
                "{id}: the artifact is about {found} and this host is {host}"
            ),
            Self::KernelBuildMismatch { host, found } => write!(
                f,
                "{id}: the artifact is about kernel build `{found}` and this host runs `{host}`"
            ),
            Self::ResultNotPass => {
                write!(f, "{id}: the conformance suite did not report `pass`")
            }
            Self::TimestampUnparseable { field, value } => write!(
                f,
                "{id}: `{field}` is `{value}`, which is not an RFC 3339 instant"
            ),
            Self::Expired { expires_at, now } => write!(
                f,
                "{id}: the artifact expired at {expires_at} and it is now {now}; an expired \
                 artifact is treated as absent"
            ),
            Self::ProducedInTheFuture { produced_at, now } => write!(
                f,
                "{id}: the artifact claims to have been produced at {produced_at}, which is \
                 after {now}"
            ),
            Self::StaleBeyondMaxAge {
                age_millis,
                max_age_millis,
            } => write!(
                f,
                "{id}: the artifact is {age_millis}ms old, above the configured maximum of \
                 {max_age_millis}ms"
            ),
            Self::TestSuiteNotAccepted { digest } => write!(
                f,
                "{id}: `{digest}` is not on the operator's accepted-suite list"
            ),
            Self::SuiteLacksRequiredDenials { digest, missing } => {
                let names: Vec<&str> = missing.iter().map(|d| d.id()).collect();
                write!(
                    f,
                    "{id}: suite `{digest}` does not demonstrate {}; a `pass` from a suite \
                     lacking the required negative tests is not acceptable",
                    names.join(", ")
                )
            }
            Self::MechanismIsNotAStructuralBoundary { mechanism } => write!(
                f,
                "{id}: `{mechanism}` is a resource-control mechanism and MUST NOT be presented \
                 as the isolation boundary"
            ),
            Self::MechanismNotPermittedOnOs { mechanism, os } => {
                write!(f, "{id}: `{mechanism}` is not a {os} mechanism")
            }
            Self::SandboxImplDigestMismatch { deployed, attested } => write!(
                f,
                "{id}: the artifact attests to implementation `{attested}` and `{deployed}` is \
                 deployed here"
            ),
        }
    }
}

impl std::error::Error for GateRefusal {}

// ---------------------------------------------------------------------------
// The gate
// ---------------------------------------------------------------------------

/// Decide whether a third-party grant may run natively, and route it either way.
///
/// This is the function the deliverable is about. It never returns a value that lets a
/// caller run natively without the gate having passed, because the only such value is
/// [`NativeRoutingWitness`] and [`gate_native_routing`] is its only producer.
///
/// # The fallback is a choice between two *stronger* places, never a downgrade
///
/// On a refusal the policy's `fallbacks` are consulted in order, except for a `_v2`
/// selection (an approved connector call), which is refused outright. An empty list yields
/// [`RoutingDecision::Refuse`] — the fail-closed direction — and because
/// [`StrongerExecutor`] has no native member, no configuration of the policy can turn a
/// refusal into a native run.
pub fn route_third_party_grant(
    selection: &ProfileSelection,
    artifact: Option<UnverifiedArtifact>,
    policy: &GrantRouterPolicy,
    host: &HostFacts,
    now: UnixMillis,
) -> RoutingDecision {
    match gate_native_routing(selection, artifact, policy, host, now) {
        Ok(witness) => RoutingDecision::Native(witness),
        // An approved connector call that needs `_v2` and has no passing, matching `_v2`
        // artifact is REFUSED before anything is sent: never run under `_v1`, outside the
        // confinement, or elsewhere (TPWI § "Department SaaS connector hosts through the
        // out-of-uid broker", rule 7). The fallback list is a session's, not a call's.
        Err(refusal) if matches!(selection, ProfileSelection::ThirdPartyNativeMinimalV2(_)) => {
            RoutingDecision::Refuse { refusal }
        }
        Err(refusal) => match policy.fallbacks.first() {
            Some(executor) => RoutingDecision::FallBack {
                refusal,
                executor: *executor,
            },
            None => RoutingDecision::Refuse { refusal },
        },
    }
}

/// The gate itself: the spec's five conditions, in the spec's order.
///
/// # The order, written as what the code does
///
/// 0. The **selection** is resolved. A generic profile that is not aliased is refused
///    here, before the artifact is looked at, because the question "may this selection
///    ever run natively" does not depend on any artifact.
/// 1. The artifact's **signature** is verified — and by the construction of
///    [`UnverifiedArtifact`] no field can be read before it is, so this is not a
///    convention.
/// 2. **Exact match** on `(profile_name, profile_version, os, kernel_build)`.
/// 3. `result == "pass"`.
/// 4. **Non-expired**, then non-stale.
/// 5. The **suite** is accepted, covers the required denials, uses a structural
///    mechanism permitted on this OS, and describes the deployed implementation.
///
/// Nothing between these stages has a side effect — the gate creates nothing, opens
/// nothing, and writes nothing — so the ordering is observable only through **which
/// refusal wins when two would fire**. That is a precedence claim rather than an
/// ordering claim, and the standard's rule for one is explicit: the only fixture that
/// can pin it is an input failing *both* checks plus a control with the same object
/// failing only the later one. There is one such pair per adjacent stage in `tests/`.
pub fn gate_native_routing(
    selection: &ProfileSelection,
    artifact: Option<UnverifiedArtifact>,
    policy: &GrantRouterPolicy,
    host: &HostFacts,
    now: UnixMillis,
) -> Result<NativeRoutingWitness, GateRefusal> {
    // ---- 0. the selection ----
    //
    // The selection fixes BOTH halves of the profile identity the artifact must match:
    // the name (`_v1` or `_v2`) and the version. A generic alias names a `_v1` version
    // only (`specs/Sandbox-Profiles.md`, the M8 note), so it resolves to `_v1`'s name
    // whatever version it carries, and a `_v2` artifact can never satisfy it.
    let (wanted_profile, wanted_version) = match selection {
        ProfileSelection::ThirdPartyNativeMinimal { version } => {
            (ThirdPartyProfile::MinimalV1, version.clone())
        }
        ProfileSelection::ThirdPartyNativeMinimalV2(call) => {
            (ThirdPartyProfile::MinimalV2, call.version.clone())
        }
        ProfileSelection::Generic(generic) => match policy.profile_aliases.get(generic) {
            // An alias re-points the selection and buys nothing else: every condition
            // below still runs, so an alias to a failing artifact is still a refusal.
            Some(alias) => (ThirdPartyProfile::MinimalV1, alias.profile_version.clone()),
            None => {
                return Err(GateRefusal::GenericProfileNotAliased {
                    requested: *generic,
                });
            }
        },
    };

    // ---- 1. the signature, before any field ----
    let Some(artifact) = artifact else {
        return Err(GateRefusal::ArtifactAbsent);
    };
    let verified: VerifiedArtifact =
        artifact.verify(&policy.trust_root).map_err(GateRefusal::Signature)?;
    // Only now are there fields.
    let fields = verified.artifact();

    // ---- 2. exact match on (profile_name, profile_version, os, kernel_build) ----
    //
    // Each comparison is `!=` on the whole value. Not `starts_with`, not
    // `eq_ignore_ascii_case`, not a prefix: this campaign has twice accepted an
    // attacker-controlled extension of an expected identity because a check was degraded
    // to `starts_with`, and the four mandatory fixture shapes for an identity comparison
    // (extension with and without a boundary, proper prefix, empty, case variant) are in
    // `tests/` for each of these four fields.
    //
    // The name compared is the SELECTED profile's, so a `_v1` artifact never satisfies a
    // `_v2` selection and a `_v2` artifact never satisfies a `_v1` one: an artifact
    // measured without the connector port cannot vouch for the profile that grants it.
    if fields.profile_name != wanted_profile.name() {
        return Err(GateRefusal::ProfileNameMismatch {
            expected: wanted_profile.name(),
            found: fields.profile_name.clone(),
        });
    }
    if fields.profile_version != wanted_version {
        return Err(GateRefusal::ProfileVersionMismatch {
            expected: wanted_version,
            found: fields.profile_version.clone(),
        });
    }
    if fields.os != host.os {
        return Err(GateRefusal::OsMismatch {
            host: host.os,
            found: fields.os,
        });
    }
    if fields.kernel_build != host.kernel_build {
        return Err(GateRefusal::KernelBuildMismatch {
            host: host.kernel_build.clone(),
            found: fields.kernel_build.clone(),
        });
    }

    // ---- 3. result == pass ----
    if fields.result != ConformanceResult::Pass {
        return Err(GateRefusal::ResultNotPass);
    }

    // ---- 4. non-expired, then non-stale ----
    //
    // The spec's condition is **`now < expires_at`**, so the refusal is its negation,
    // `now >= expires_at`, and the boundary instant itself is therefore **EXPIRED**.
    //
    // The `>=` is the whole of the bound and it is the one character a reader must check
    // against the spec: `>` would make the boundary instant valid. An earlier draft wrote
    // this as `!(now < expires_at)` to mirror the spec's wording literally; clippy's
    // `nonminimal_bool` correctly objects, and fighting a workspace-wide lint for a
    // stylistic echo is the wrong trade — so the mapping lives in this comment and
    // `the_expiry_bound_is_exclusive_at_the_boundary_instant` pins the behaviour at and on
    // both sides of the instant.
    let Some(expires_at) = fields.expires_at_millis() else {
        return Err(GateRefusal::TimestampUnparseable {
            field: "expires_at",
            value: fields.expires_at.clone(),
        });
    };
    if now >= expires_at {
        return Err(GateRefusal::Expired { expires_at, now });
    }
    let Some(produced_at) = fields.produced_at_millis() else {
        return Err(GateRefusal::TimestampUnparseable {
            field: "produced_at",
            value: fields.produced_at.clone(),
        });
    };
    if produced_at > now {
        return Err(GateRefusal::ProducedInTheFuture { produced_at, now });
    }
    // Both operands are absolute instants of the same unit, so the subtraction is an
    // age and not a scaled window. `saturating_sub` because a hostile `produced_at` of
    // `i64::MIN` would otherwise overflow — axis 4 on an attacker-supplied field.
    let age_millis = now.0.saturating_sub(produced_at.0);
    // An age exactly equal to the maximum is NOT stale: a maximum is a value the age may
    // take. The opposite inclusivity from expiry above, deliberately, and both ends have
    // a fixture assembled from the bound.
    if age_millis > policy.max_artifact_age_millis {
        return Err(GateRefusal::StaleBeyondMaxAge {
            age_millis,
            max_age_millis: policy.max_artifact_age_millis,
        });
    }

    // ---- 5. the suite, its coverage, its mechanism, and the deployed implementation ----
    let Some(suite) = policy.accepted_suites.get(&fields.test_suite_digest) else {
        return Err(GateRefusal::TestSuiteNotAccepted {
            digest: fields.test_suite_digest.clone(),
        });
    };
    let missing = suite.missing_required_denials();
    if !missing.is_empty() {
        return Err(GateRefusal::SuiteLacksRequiredDenials {
            digest: fields.test_suite_digest.clone(),
            missing,
        });
    }
    if !suite.isolation_mechanism.is_structural_boundary() {
        return Err(GateRefusal::MechanismIsNotAStructuralBoundary {
            mechanism: suite.isolation_mechanism,
        });
    }
    if !suite.isolation_mechanism.permitted_on(host.os) {
        return Err(GateRefusal::MechanismNotPermittedOnOs {
            mechanism: suite.isolation_mechanism,
            os: host.os,
        });
    }
    if fields.sandbox_impl_digest != host.deployed_sandbox_impl_digest {
        return Err(GateRefusal::SandboxImplDigestMismatch {
            deployed: host.deployed_sandbox_impl_digest.clone(),
            attested: fields.sandbox_impl_digest.clone(),
        });
    }

    Ok(NativeRoutingWitness {
        os: fields.os,
        kernel_build: fields.kernel_build.clone(),
        profile: wanted_profile,
        profile_version: fields.profile_version.clone(),
        mechanism: suite.isolation_mechanism,
        _sealed: (),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conformance::{
        ConformanceTrustRoot, SandboxConformanceArtifact, THIRD_PARTY_PROFILE_VERSION,
        sign_conformance_payload, verifying_key_for,
    };

    const SEED: [u8; 32] = [11u8; 32];
    const SUITE: &str = "sha256:suite";
    const IMPL: &str = "sha256:impl";
    const KERNEL: &str = "6.12.85";

    /// The instant every fixture is expressed relative to, so no fixture carries a
    /// literal date that a reader has to compare against another literal date.
    fn now() -> UnixMillis {
        UnixMillis::parse_rfc3339("2026-10-01T00:00:00Z").expect("fixture instant")
    }

    const DAY: i64 = 24 * 60 * 60 * 1000;

    fn artifact_for(os: ConformanceOs) -> SandboxConformanceArtifact {
        SandboxConformanceArtifact {
            profile_name: THIRD_PARTY_PROFILE_NAME.to_string(),
            profile_version: THIRD_PARTY_PROFILE_VERSION.to_string(),
            os,
            kernel_build: KERNEL.to_string(),
            sandbox_impl_digest: IMPL.to_string(),
            test_suite_digest: SUITE.to_string(),
            result: ConformanceResult::Pass,
            // 10 days old, expiring in 10 days: comfortably inside both bounds, so a
            // fixture that fails does so for the reason it changed.
            produced_at: now().saturating_add_millis(-10 * DAY).to_rfc3339(),
            expires_at: now().saturating_add_millis(10 * DAY).to_rfc3339(),
        }
    }

    fn sign(artifact: &SandboxConformanceArtifact) -> UnverifiedArtifact {
        let payload = artifact.to_canonical_json();
        UnverifiedArtifact::new(payload.clone(), sign_conformance_payload(&SEED, &payload))
    }

    fn mechanism_for(os: ConformanceOs) -> IsolationMechanism {
        match os {
            ConformanceOs::Linux => IsolationMechanism::LinuxNamespacesSeccompLandlock,
            ConformanceOs::MacOs => IsolationMechanism::MacosAppSandbox,
            ConformanceOs::Windows => IsolationMechanism::WindowsHyperVContainer,
        }
    }

    fn policy_for(os: ConformanceOs) -> GrantRouterPolicy {
        GrantRouterPolicy {
            trust_root: ConformanceTrustRoot::new().with_key(verifying_key_for(&SEED)),
            max_artifact_age_millis: 30 * DAY,
            ..GrantRouterPolicy::empty()
        }
        .accepting(AcceptedSuite::fully_covering(SUITE, mechanism_for(os)))
    }

    fn host_for(os: ConformanceOs) -> HostFacts {
        HostFacts {
            os,
            kernel_build: KERNEL.to_string(),
            deployed_sandbox_impl_digest: IMPL.to_string(),
        }
    }

    fn named_selection() -> ProfileSelection {
        ProfileSelection::ThirdPartyNativeMinimal {
            version: THIRD_PARTY_PROFILE_VERSION.to_string(),
        }
    }

    /// Run the gate over the standard fixture for `os`, with `mutate` applied to the
    /// artifact first. The one-variable harness: every negative case below differs from
    /// the positive control in exactly what its closure changes.
    fn gate_with(
        os: ConformanceOs,
        mutate: impl FnOnce(&mut SandboxConformanceArtifact),
    ) -> Result<NativeRoutingWitness, GateRefusal> {
        let mut artifact = artifact_for(os);
        mutate(&mut artifact);
        gate_native_routing(
            &named_selection(),
            Some(sign(&artifact)),
            &policy_for(os),
            &host_for(os),
            now(),
        )
    }

    // -----------------------------------------------------------------------
    // The positive control, FIRST, and for all three OSes
    // -----------------------------------------------------------------------

    /// **THE** positive control. Every refusal below is otherwise equally consistent
    /// with a gate that refuses everything — which is the single most common way a
    /// security test passes while testing nothing.
    ///
    /// Run for all three OSes, because the gate is per-platform and a control on Linux
    /// alone would leave the macOS and Windows match arms unexercised.
    #[test]
    fn a_matching_passing_artifact_admits_native_routing_on_every_os() {
        for os in ConformanceOs::ALL {
            let witness = gate_with(*os, |_| {})
                .unwrap_or_else(|e| panic!("the good artifact must pass on {os}: {e}"));
            assert_eq!(witness.os(), *os);
            assert_eq!(witness.kernel_build(), KERNEL);
            assert_eq!(witness.profile_version(), THIRD_PARTY_PROFILE_VERSION);
            assert_eq!(witness.mechanism(), mechanism_for(*os));
            // The witness's own invariant, asserted rather than documented.
            assert!(witness.mechanism().is_structural_boundary());
        }
    }

    /// The witness can only come from the gate, so the decision type cannot express a
    /// native run that did not pass it. Asserted as a property of the three variants
    /// rather than as a sentence.
    #[test]
    fn only_a_gated_decision_is_native() {
        let native = route_third_party_grant(
            &named_selection(),
            Some(sign(&artifact_for(ConformanceOs::Linux))),
            &policy_for(ConformanceOs::Linux),
            &host_for(ConformanceOs::Linux),
            now(),
        );
        assert!(native.is_native());
        assert!(native.refusal().is_none());

        // With nowhere to fall back to, a refusal is a refusal.
        let refused = route_third_party_grant(
            &named_selection(),
            None,
            &policy_for(ConformanceOs::Linux),
            &host_for(ConformanceOs::Linux),
            now(),
        );
        assert!(!refused.is_native());
        assert_eq!(
            refused.refusal().map(GateRefusal::id),
            Some("third_party_native_conformance_artifact_absent")
        );
        assert!(matches!(refused, RoutingDecision::Refuse { .. }));

        // With a stronger executor configured, the same refusal routes there — and the
        // refusal is CARRIED, not swallowed.
        let mut policy = policy_for(ConformanceOs::Linux);
        policy.fallbacks = vec![StrongerExecutor::LocalMicroVm];
        let fell_back = route_third_party_grant(
            &named_selection(),
            None,
            &policy,
            &host_for(ConformanceOs::Linux),
            now(),
        );
        assert!(!fell_back.is_native());
        match fell_back {
            RoutingDecision::FallBack { refusal, executor } => {
                assert_eq!(executor, StrongerExecutor::LocalMicroVm);
                assert_eq!(refusal, GateRefusal::ArtifactAbsent);
            }
            other => panic!("expected a fallback, got {other:?}"),
        }
    }

    /// **"never silently downgraded"**, as a property of the closed executor set rather
    /// than as a claim: no fallback is a native host process.
    #[test]
    fn no_fallback_executor_is_native() {
        assert_eq!(StrongerExecutor::ALL.len(), 2);
        let ids: Vec<&str> = StrongerExecutor::ALL.iter().map(|e| e.id()).collect();
        assert_eq!(ids, vec!["local-micro-vm", "remote-operator-plane"]);
        // Driven from an exhaustive match, so an executor added without a decision does
        // not compile.
        for executor in StrongerExecutor::ALL {
            let is_stronger_than_a_native_process = match executor {
                StrongerExecutor::LocalMicroVm | StrongerExecutor::RemoteOperatorPlane => true,
            };
            assert!(is_stronger_than_a_native_process, "{executor}");
        }
    }

    // -----------------------------------------------------------------------
    // The numeric bounds, assembled FROM the bound
    // -----------------------------------------------------------------------

    /// `now < expires_at`: the boundary instant is EXPIRED.
    ///
    /// Four cells, each one millisecond apart, so `>` versus `>=` on `expires_at` is
    /// decided rather than inferred. A `THRESHOLD + 1` assertion cannot detect the
    /// threshold moving, which is precisely what M13 paid for.
    #[test]
    fn the_expiry_bound_is_exclusive_at_the_boundary_instant() {
        // One millisecond BEFORE the horizon: valid.
        let one_before = gate_with(ConformanceOs::Linux, |a| {
            a.expires_at = now().saturating_add_millis(1).to_rfc3339();
        });
        // RFC 3339 at second resolution cannot express a millisecond, so the fixtures
        // are built in whole seconds and the assertion is about the SECOND boundary.
        // Stated rather than left as a puzzle: `to_rfc3339` truncates to seconds, so a
        // +1ms horizon renders identically to the instant itself.
        assert!(
            one_before.is_err(),
            "a sub-second horizon truncates to the boundary instant, which is expired"
        );

        // AT the boundary, to the second: expired.
        let at_bound = gate_with(ConformanceOs::Linux, |a| {
            a.expires_at = now().to_rfc3339();
        })
        .expect_err("now == expires_at must be expired");
        assert_eq!(
            at_bound.id(),
            "third_party_native_conformance_artifact_expired"
        );
        assert_eq!(
            at_bound,
            GateRefusal::Expired {
                expires_at: now(),
                now: now()
            },
            "the refusal must carry both instants, so an operator can see the comparison"
        );

        // ONE SECOND PAST the boundary: expired, same kind.
        let past = gate_with(ConformanceOs::Linux, |a| {
            a.expires_at = now().saturating_add_millis(-1000).to_rfc3339();
        })
        .expect_err("a past horizon must be expired");
        assert_eq!(past.id(), "third_party_native_conformance_artifact_expired");

        // ONE SECOND BEFORE the boundary: valid. THE POSITIVE CONTROL for this bound,
        // and the cell that distinguishes "the expiry check works" from "every artifact
        // is expired".
        gate_with(ConformanceOs::Linux, |a| {
            a.expires_at = now().saturating_add_millis(1000).to_rfc3339();
        })
        .expect("one second before the horizon must be valid");
    }

    /// Staleness is the other inclusivity: an age exactly equal to the maximum is NOT
    /// stale. Both cells are derived from `max_artifact_age_millis`, so neither can
    /// drift from the bound it is about.
    #[test]
    fn the_staleness_bound_is_inclusive_at_the_maximum_age() {
        let policy = policy_for(ConformanceOs::Linux);
        let max = policy.max_artifact_age_millis;
        assert_eq!(max, 30 * DAY, "the fixture's bound, stated once");

        let run = |produced_offset: i64| {
            let mut artifact = artifact_for(ConformanceOs::Linux);
            artifact.produced_at = now().saturating_add_millis(produced_offset).to_rfc3339();
            // The horizon must stay in the future, or expiry pre-empts staleness and the
            // fixture measures the wrong bound — the one-variable rule applied to clocks.
            artifact.expires_at = now().saturating_add_millis(10 * DAY).to_rfc3339();
            gate_native_routing(
                &named_selection(),
                Some(sign(&artifact)),
                &policy_for(ConformanceOs::Linux),
                &host_for(ConformanceOs::Linux),
                now(),
            )
        };

        // EXACTLY at the maximum age: accepted.
        run(-max).expect("an age exactly equal to the maximum is not stale");

        // ---- CENSUS ROW R11: THE MILLISECOND CELL ----
        //
        // The row widened the bound by one **millisecond** and survived, because the cells
        // here were one **second** apart: `run` builds its timestamps with
        // `UnixMillis::to_rfc3339`, which renders at `SecondsFormat::Secs` and therefore
        // cannot express a sub-second age at all.
        //
        // I first triaged that as legitimately unobservable, with what looked like a proof:
        // the maximum age is a multiple of 1000, so no age `1000k` can equal `max + 1`. THAT
        // PROOF WAS WRONG, and the way it was wrong is the lesson — it was a proof about the
        // domain MY FIXTURES reach, not about the domain THE CODE ACCEPTS.
        // `UnixMillis::parse_rfc3339` delegates to `chrono::DateTime::parse_from_rfc3339`,
        // which accepts RFC 3339's `time-secfrac`, so an artifact from any other producer
        // carries millisecond precision and the distinguishing input exists.
        //
        // THE PREMISE IS ASSERTED FIRST rather than assumed, because the whole cell rests on
        // it: if the parser truncated fractions, the age below would be a whole second and
        // this would silently become a duplicate of the cell above.
        let fractional = UnixMillis::parse_rfc3339("2026-09-01T00:00:00.001Z")
            .expect("the parser must accept RFC 3339 fractional seconds");
        let whole = UnixMillis::parse_rfc3339("2026-09-01T00:00:00Z").expect("whole seconds");
        assert_eq!(
            fractional.0 - whole.0,
            1,
            "the parser must carry MILLISECOND precision, or the cell below is not a \
             millisecond cell"
        );

        // An age of exactly `max + 1` ms, built from a hand-written millisecond timestamp so
        // the fixture does not inherit `to_rfc3339`'s second-resolution truncation. One
        // millisecond past the bound must be STALE; under the mutation `> max + 1` it is not.
        let produced_ms = now().0 - (max + 1);
        let produced = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(produced_ms)
            .expect("in range")
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let mut one_ms_past = artifact_for(ConformanceOs::Linux);
        one_ms_past.produced_at = produced;
        one_ms_past.expires_at = now().saturating_add_millis(10 * DAY).to_rfc3339();
        // The age really is max + 1, checked rather than trusted.
        assert_eq!(
            now().0 - one_ms_past.produced_at_millis().expect("parses").0,
            max + 1
        );
        let one_ms_refusal = gate_native_routing(
            &named_selection(),
            Some(sign(&one_ms_past)),
            &policy_for(ConformanceOs::Linux),
            &host_for(ConformanceOs::Linux),
            now(),
        )
        .expect_err("ONE MILLISECOND past the maximum must be stale");
        assert_eq!(
            one_ms_refusal.id(),
            "third_party_native_conformance_artifact_stale"
        );
        match one_ms_refusal {
            GateRefusal::StaleBeyondMaxAge { age_millis, .. } => {
                assert_eq!(
                    age_millis,
                    max + 1,
                    "the age must be exactly one past the bound"
                )
            }
            other => panic!("expected staleness, got {other}"),
        }

        // ONE SECOND past it: stale as well, which keeps the coarser cell as a second,
        // independent witness rather than deleting it.
        let stale = run(-(max + 1000)).expect_err("one second past the maximum must be stale");
        assert_eq!(stale.id(), "third_party_native_conformance_artifact_stale");
        match stale {
            GateRefusal::StaleBeyondMaxAge {
                age_millis,
                max_age_millis,
            } => {
                assert_eq!(max_age_millis, max);
                assert_eq!(
                    age_millis,
                    max + 1000,
                    "the age is reported, not approximated"
                );
            }
            other => panic!("expected staleness, got {other}"),
        }
    }

    /// An artifact dated in the future has a negative age, so `age > max` can never fire
    /// on it. Its own arm, and the fixture that proves the arm is reachable.
    #[test]
    fn an_artifact_produced_in_the_future_is_refused_rather_than_never_stale() {
        let refusal = gate_with(ConformanceOs::Linux, |a| {
            a.produced_at = now().saturating_add_millis(1000).to_rfc3339();
        })
        .expect_err("a future production date must refuse");
        assert_eq!(
            refusal.id(),
            "third_party_native_artifact_produced_in_the_future"
        );
        // The control, one variable: the same instant one second EARLIER is accepted, so
        // the arm is about the direction and not about the magnitude.
        gate_with(ConformanceOs::Linux, |a| {
            a.produced_at = now().to_rfc3339();
        })
        .expect("produced exactly now is not in the future");
    }

    /// The spec says the router treats an expired artifact **as absent**. The refusal
    /// kinds differ — those are different operator actions — but the routing
    /// *consequence* must be identical, and that is asserted by comparing the decisions
    /// rather than by reading a predicate.
    #[test]
    fn an_expired_artifact_routes_exactly_as_an_absent_one() {
        let mut policy = policy_for(ConformanceOs::Linux);
        policy.fallbacks = vec![StrongerExecutor::RemoteOperatorPlane];

        let mut expired = artifact_for(ConformanceOs::Linux);
        expired.expires_at = now().saturating_add_millis(-DAY).to_rfc3339();

        let from_expired = route_third_party_grant(
            &named_selection(),
            Some(sign(&expired)),
            &policy,
            &host_for(ConformanceOs::Linux),
            now(),
        );
        let from_absent = route_third_party_grant(
            &named_selection(),
            None,
            &policy,
            &host_for(ConformanceOs::Linux),
            now(),
        );

        // Same disposition, same destination.
        match (&from_expired, &from_absent) {
            (
                RoutingDecision::FallBack {
                    executor: a,
                    refusal: ra,
                },
                RoutingDecision::FallBack {
                    executor: b,
                    refusal: rb,
                },
            ) => {
                assert_eq!(
                    a, b,
                    "an expired artifact must route where an absent one does"
                );
                // And the refusals are DIFFERENT kinds, which is the half that makes the
                // equivalence a routing claim rather than a collapse of diagnostics.
                assert_ne!(ra.id(), rb.id());
                assert!(ra.is_treated_as_absent() && rb.is_treated_as_absent());
            }
            other => panic!("both must fall back: {other:?}"),
        }

        // And the predicate is not true of everything: a failing result is NOT treated
        // as absent. Without this the `is_treated_as_absent` assertions above are
        // satisfied by a method that returns `true` unconditionally.
        let failing = GateRefusal::ResultNotPass;
        assert!(!failing.is_treated_as_absent());
        assert!(
            !GateRefusal::Signature(SignatureRefusal::Invalid).is_treated_as_absent(),
            "a mis-signed artifact is a different operator problem from a missing one"
        );
    }

    // -----------------------------------------------------------------------
    // The exact-match domain: the four MANDATORY shapes for an identity comparison
    // -----------------------------------------------------------------------

    /// `profile_name` is an identity, so it gets all four mandatory shapes: extension
    /// with and without a label boundary, a proper prefix, the empty string, and a case
    /// variant. Every one must be REFUSED, because the comparison is over an exact
    /// configured name and nothing normalizes its case.
    #[test]
    fn the_profile_name_comparison_has_all_four_mandatory_shapes() {
        let expected = THIRD_PARTY_PROFILE_NAME;
        let cases: Vec<(&str, String)> = vec![
            ("extension with a boundary", format!("{expected}_v2")),
            ("extension without a boundary", format!("{expected}x")),
            ("suffix extension", format!("{expected}.evil")),
            ("proper prefix", expected[..expected.len() - 1].to_string()),
            ("shorter prefix", "third_party".to_string()),
            ("empty", String::new()),
            ("case variant", expected.to_ascii_uppercase()),
            ("unrelated", "local".to_string()),
            ("embedded", format!("x{expected}x")),
        ];
        for (shape, name) in cases {
            let refusal = gate_with(ConformanceOs::Linux, |a| a.profile_name = name.clone())
                .err()
                .unwrap_or_else(|| panic!("{shape} ({name:?}): must refuse"));
            // Assert the refusal VALUE, not merely that something refused. The standard's
            // rule: a refusal credited to the wrong stage is a false claim about which
            // check is load-bearing, and the stage it was credited away from then has no
            // coverage. An `empty` name, for instance, would also fail the *version*
            // compare if the name check were deleted — so without this assertion the row
            // would stay green against a missing name check.
            assert_eq!(
                refusal.id(),
                "third_party_native_profile_name_mismatch",
                "{shape} ({name:?}) was refused by the wrong stage"
            );
        }
        // THE POSITIVE CONTROL for the whole table: the exact name is ACCEPTED. Nine
        // refusals are equally consistent with a comparison that rejects anything it is
        // handed, and that is precisely how a `starts_with` degrade survives a census.
        gate_with(ConformanceOs::Linux, |a| {
            a.profile_name = THIRD_PARTY_PROFILE_NAME.to_string();
        })
        .expect("the exact profile name must be accepted");
    }

    #[test]
    fn each_exact_match_field_refuses_every_degrade_shape() {
        // A table over the four exact-match fields x the degrade shapes, so a field whose
        // comparison was loosened to `starts_with` is caught on its own row rather than
        // relying on a sibling field's coverage. This campaign has twice shipped a
        // `starts_with` degrade that every fixture missed because every negative fixture
        // used an UNRELATED value.
        struct Field {
            name: &'static str,
            expected: String,
            set: fn(&mut SandboxConformanceArtifact, String),
            refusal_id: &'static str,
        }
        let fields = vec![
            Field {
                name: "profile_name",
                expected: THIRD_PARTY_PROFILE_NAME.to_string(),
                set: |a, v| a.profile_name = v,
                refusal_id: "third_party_native_profile_name_mismatch",
            },
            Field {
                name: "profile_version",
                expected: THIRD_PARTY_PROFILE_VERSION.to_string(),
                set: |a, v| a.profile_version = v,
                refusal_id: "third_party_native_profile_version_mismatch",
            },
            Field {
                name: "kernel_build",
                expected: KERNEL.to_string(),
                set: |a, v| a.kernel_build = v,
                refusal_id: "third_party_native_kernel_build_mismatch",
            },
            Field {
                name: "sandbox_impl_digest",
                expected: IMPL.to_string(),
                set: |a, v| a.sandbox_impl_digest = v,
                refusal_id: "third_party_native_sandbox_impl_digest_mismatch",
            },
        ];
        let mut cells = 0usize;
        for field in &fields {
            let e = &field.expected;
            let shapes: Vec<(&str, String)> = vec![
                ("extension, boundary", format!("{e}.evil")),
                ("extension, no boundary", format!("{e}evil")),
                ("proper prefix", e[..e.len() - 1].to_string()),
                ("empty", String::new()),
                ("case variant", e.to_ascii_uppercase()),
                ("embedded", format!("x{e}x")),
                ("unrelated", "totally-different".to_string()),
                ("whitespace suffix", format!("{e} ")),
            ];
            for (shape, value) in shapes {
                // A case variant of a value that is already lowercase-only is the value
                // itself, which would be a positive control in a negative column.
                if value == *e {
                    continue;
                }
                cells += 1;
                let refusal = gate_with(ConformanceOs::Linux, |a| (field.set)(a, value.clone()))
                    .err()
                    .unwrap_or_else(|| {
                        panic!("{}: {shape} ({value:?}) must be refused", field.name)
                    });
                // Each field's OWN refusal id. This is what makes the table a per-field
                // check rather than "something refused somewhere": with the name check
                // deleted, a bad `profile_name` would be caught by the *version* compare
                // and a row asserting only `is_err()` would stay green.
                assert_eq!(
                    refusal.id(),
                    field.refusal_id,
                    "{}: {shape} ({value:?}) was refused by the wrong stage",
                    field.name
                );
            }
            // THE POSITIVE CONTROL per field: the exact value is accepted. Without one per
            // field, a field whose comparison rejects everything passes its whole row.
            gate_with(ConformanceOs::Linux, |a| (field.set)(a, e.clone())).unwrap_or_else(|err| {
                panic!("{}: the exact value must be accepted: {err}", field.name)
            });
        }
        assert!(cells >= 28, "the degrade table shrank to {cells} cells");
    }

    /// The OS comparison is over a closed enum, so the sweep is exhaustive: every
    /// (artifact OS, host OS) pair, with the diagonal accepted and every off-diagonal
    /// cell refused. Nine cells, and the diagonal is the positive control.
    #[test]
    fn the_os_match_is_exhaustive_over_the_closed_domain() {
        let mut cells = 0usize;
        let mut accepted = Vec::new();
        for host_os in ConformanceOs::ALL {
            for artifact_os in ConformanceOs::ALL {
                cells += 1;
                let mut artifact = artifact_for(*artifact_os);
                artifact.os = *artifact_os;
                let outcome = gate_native_routing(
                    &named_selection(),
                    Some(sign(&artifact)),
                    &policy_for(*host_os),
                    &host_for(*host_os),
                    now(),
                );
                if host_os == artifact_os {
                    outcome.unwrap_or_else(|e| panic!("the diagonal must pass: {host_os}: {e}"));
                    accepted.push(host_os.id());
                } else {
                    let refusal = outcome.expect_err("an off-diagonal cell must refuse");
                    assert_eq!(
                        refusal.id(),
                        "third_party_native_os_mismatch",
                        "artifact {artifact_os} against host {host_os}"
                    );
                }
            }
        }
        assert_eq!(cells, 9);
        assert_eq!(accepted, vec!["linux", "macos", "windows"]);
    }

    // -----------------------------------------------------------------------
    // result, suite, coverage, mechanism
    // -----------------------------------------------------------------------

    #[test]
    fn a_failing_artifact_disables_native_routing() {
        let refusal = gate_with(ConformanceOs::Linux, |a| a.result = ConformanceResult::Fail)
            .expect_err("a failing artifact must refuse");
        assert_eq!(
            refusal.id(),
            "third_party_native_conformance_result_not_pass"
        );
    }

    #[test]
    fn an_unaccepted_suite_digest_refuses() {
        let refusal = gate_with(ConformanceOs::Linux, |a| {
            a.test_suite_digest = "sha256:never-seen".to_string();
        })
        .expect_err("an unknown suite must refuse");
        assert_eq!(refusal.id(), "third_party_native_test_suite_not_accepted");
    }

    /// The spec: the router MUST NOT treat a `pass` artifact lacking the negative-test
    /// coverage as acceptable. One required denial removed from the operator's suite
    /// entry, with the artifact unchanged and still `pass`.
    #[test]
    fn a_passing_artifact_from_a_suite_lacking_a_required_denial_is_refused() {
        for dropped in DemonstratedDenial::REQUIRED {
            let mut suite = AcceptedSuite::fully_covering(
                SUITE,
                IsolationMechanism::LinuxNamespacesSeccompLandlock,
            );
            suite.demonstrated_denials.remove(dropped);
            let policy = GrantRouterPolicy {
                trust_root: ConformanceTrustRoot::new().with_key(verifying_key_for(&SEED)),
                max_artifact_age_millis: 30 * DAY,
                ..GrantRouterPolicy::empty()
            }
            .accepting(suite);
            let refusal = gate_native_routing(
                &named_selection(),
                Some(sign(&artifact_for(ConformanceOs::Linux))),
                &policy,
                &host_for(ConformanceOs::Linux),
                now(),
            )
            .err()
            .unwrap_or_else(|| panic!("dropping {dropped} must refuse"));
            assert_eq!(
                refusal.id(),
                "third_party_native_suite_lacks_required_denials",
                "dropping {dropped} must be refused by the COVERAGE stage"
            );
            // …and the refusal must NAME the missing denial, or an operator cannot act on it.
            assert!(
                refusal.to_string().contains(dropped.id()),
                "the refusal must name {dropped}: {refusal}"
            );
        }

        // THE CONTROL, one variable: dropping a NON-required denial still passes, so the
        // refusal is about the required set and not about any edit to the suite entry.
        let mut suite = AcceptedSuite::fully_covering(
            SUITE,
            IsolationMechanism::LinuxNamespacesSeccompLandlock,
        );
        suite.demonstrated_denials.remove(&DemonstratedDenial::AbstractUnixSocket);
        let policy = GrantRouterPolicy {
            trust_root: ConformanceTrustRoot::new().with_key(verifying_key_for(&SEED)),
            max_artifact_age_millis: 30 * DAY,
            ..GrantRouterPolicy::empty()
        }
        .accepting(suite);
        gate_native_routing(
            &named_selection(),
            Some(sign(&artifact_for(ConformanceOs::Linux))),
            &policy,
            &host_for(ConformanceOs::Linux),
            now(),
        )
        .expect("dropping an optional denial must still pass");
    }

    /// **The Windows requirement, as a gate decision.** A job-object-only configuration
    /// must FAIL the gate, and the refusal must name the mechanism — "job objects are a
    /// resource-control mechanism and MUST NOT be presented as the isolation boundary."
    #[test]
    fn a_job_object_only_windows_configuration_fails_the_gate() {
        let policy = GrantRouterPolicy {
            trust_root: ConformanceTrustRoot::new().with_key(verifying_key_for(&SEED)),
            max_artifact_age_millis: 30 * DAY,
            ..GrantRouterPolicy::empty()
        }
        .accepting(AcceptedSuite::fully_covering(
            SUITE,
            IsolationMechanism::WindowsJobObjectOnly,
        ));
        let refusal = gate_native_routing(
            &named_selection(),
            Some(sign(&artifact_for(ConformanceOs::Windows))),
            &policy,
            &host_for(ConformanceOs::Windows),
            now(),
        )
        .expect_err("a job-object-only configuration must fail the gate");
        assert_eq!(
            refusal.id(),
            "third_party_native_mechanism_is_not_a_structural_boundary"
        );
        assert_eq!(
            refusal,
            GateRefusal::MechanismIsNotAStructuralBoundary {
                mechanism: IsolationMechanism::WindowsJobObjectOnly
            }
        );
        // The diagnostic must say WHY, in the spec's own terms, because this is the
        // sentence an operator reads when their Windows fleet stops routing natively.
        let rendered = refusal.to_string();
        assert!(rendered.contains("resource-control"), "{rendered}");
        assert!(rendered.contains("MUST NOT"), "{rendered}");

        // THE CONTROL, one variable changed: the same Windows artifact against a suite
        // that used a real VM/container sandbox PASSES. Without it, this test is
        // satisfied by a gate that refuses Windows outright — which would be a different
        // bug wearing the same green tick.
        for good in [
            IsolationMechanism::WindowsHyperVContainer,
            IsolationMechanism::WindowsVm,
            IsolationMechanism::MicroVm,
        ] {
            let policy = GrantRouterPolicy {
                trust_root: ConformanceTrustRoot::new().with_key(verifying_key_for(&SEED)),
                max_artifact_age_millis: 30 * DAY,
                ..GrantRouterPolicy::empty()
            }
            .accepting(AcceptedSuite::fully_covering(SUITE, good));
            let witness = gate_native_routing(
                &named_selection(),
                Some(sign(&artifact_for(ConformanceOs::Windows))),
                &policy,
                &host_for(ConformanceOs::Windows),
                now(),
            )
            .unwrap_or_else(|e| panic!("{good} must pass on windows: {e}"));
            assert_eq!(witness.mechanism(), good);
        }
    }

    /// A mechanism that is structural but belongs to another OS is refused by its own
    /// arm, which a `is_structural_boundary` check alone would pass.
    #[test]
    fn a_structural_mechanism_from_another_os_is_still_refused() {
        let policy = GrantRouterPolicy {
            trust_root: ConformanceTrustRoot::new().with_key(verifying_key_for(&SEED)),
            max_artifact_age_millis: 30 * DAY,
            ..GrantRouterPolicy::empty()
        }
        .accepting(AcceptedSuite::fully_covering(
            SUITE,
            IsolationMechanism::MacosAppSandbox,
        ));
        let refusal = gate_native_routing(
            &named_selection(),
            Some(sign(&artifact_for(ConformanceOs::Linux))),
            &policy,
            &host_for(ConformanceOs::Linux),
            now(),
        )
        .expect_err("a macOS mechanism on Linux must refuse");
        assert_eq!(
            refusal.id(),
            "third_party_native_mechanism_not_permitted_on_os"
        );
        assert!(
            IsolationMechanism::MacosAppSandbox.is_structural_boundary(),
            "the premise: this mechanism IS structural, so the refusal is about the OS"
        );
    }

    // -----------------------------------------------------------------------
    // The generic-profile domain, swept exhaustively
    // -----------------------------------------------------------------------

    /// Every generic profile is rejected without an alias, and accepted with one **only
    /// when the aliased artifact passes**. The domain is closed, so this is exhaustive
    /// rather than a sample.
    #[test]
    fn every_generic_profile_is_rejected_unless_aliased_to_a_passing_artifact() {
        assert_eq!(GenericProfile::ALL.len(), 4);
        let mut swept = Vec::new();
        for generic in GenericProfile::ALL {
            swept.push(generic.id());

            // (1) Unaliased: refused, by name.
            let refusal = gate_native_routing(
                &ProfileSelection::Generic(*generic),
                Some(sign(&artifact_for(ConformanceOs::Linux))),
                &policy_for(ConformanceOs::Linux),
                &host_for(ConformanceOs::Linux),
                now(),
            )
            .err()
            .unwrap_or_else(|| panic!("{generic} must be refused unaliased"));
            assert_eq!(
                refusal.id(),
                "third_party_native_generic_profile_rejected",
                "{generic} must be refused by the SELECTION stage, by name"
            );

            // (2) Aliased to a PASSING artifact: accepted. The positive control, without
            // which (1) is satisfied by a gate that refuses every generic selection
            // forever — which would make the spec's alias clause dead.
            let aliased = policy_for(ConformanceOs::Linux).aliasing(
                *generic,
                GenericProfileAlias {
                    profile_version: THIRD_PARTY_PROFILE_VERSION.to_string(),
                },
            );
            gate_native_routing(
                &ProfileSelection::Generic(*generic),
                Some(sign(&artifact_for(ConformanceOs::Linux))),
                &aliased,
                &host_for(ConformanceOs::Linux),
                now(),
            )
            .unwrap_or_else(|e| panic!("{generic} aliased to a passing artifact must pass: {e}"));

            // (3) Aliased to a FAILING artifact: still refused, and with the RESULT
            // refusal rather than the alias one — the escape hatch does not reach the
            // control it was not meant to relax.
            let mut failing = artifact_for(ConformanceOs::Linux);
            failing.result = ConformanceResult::Fail;
            let refusal = gate_native_routing(
                &ProfileSelection::Generic(*generic),
                Some(sign(&failing)),
                &aliased,
                &host_for(ConformanceOs::Linux),
                now(),
            )
            .err()
            .unwrap_or_else(|| panic!("{generic} aliased to a FAILING artifact must refuse"));
            // The RESULT refusal, not the alias one: the escape hatch re-points the
            // selection and leaves every other condition standing.
            assert_eq!(
                refusal.id(),
                "third_party_native_conformance_result_not_pass",
                "an alias must not reach past the result check"
            );

            // (4) Aliased, but with no artifact at all.
            let refusal = gate_native_routing(
                &ProfileSelection::Generic(*generic),
                None,
                &aliased,
                &host_for(ConformanceOs::Linux),
                now(),
            )
            .err()
            .unwrap_or_else(|| panic!("{generic} aliased with no artifact must refuse"));
            assert_eq!(
                refusal.id(),
                "third_party_native_conformance_artifact_absent",
                "an alias does not substitute for an artifact"
            );
        }
        assert_eq!(swept, vec!["local", "devcontainer", "vm", "disabled"]);
        // The three the spec names explicitly are a subset of the four, transcribed from
        // its prose rather than derived.
        let named: Vec<&str> = GenericProfile::NAMED_BY_THE_SPEC.iter().map(|p| p.id()).collect();
        assert_eq!(named, vec!["local", "devcontainer", "disabled"]);
        for p in GenericProfile::NAMED_BY_THE_SPEC {
            assert!(GenericProfile::ALL.contains(p));
        }
    }

    /// An alias to a DIFFERENT profile version does not satisfy the gate: the alias
    /// supplies the version, and the version is then matched exactly.
    #[test]
    fn an_alias_to_the_wrong_profile_version_is_refused() {
        let aliased = policy_for(ConformanceOs::Linux).aliasing(
            GenericProfile::Local,
            GenericProfileAlias {
                profile_version: "9.9.9".to_string(),
            },
        );
        let refusal = gate_native_routing(
            &ProfileSelection::Generic(GenericProfile::Local),
            Some(sign(&artifact_for(ConformanceOs::Linux))),
            &aliased,
            &host_for(ConformanceOs::Linux),
            now(),
        )
        .expect_err("an alias to an unimplemented version must refuse");
        assert_eq!(refusal.id(), "third_party_native_profile_version_mismatch");
    }

    #[test]
    fn profile_selection_resolves_configured_names() {
        assert_eq!(
            ProfileSelection::from_profile_name(THIRD_PARTY_PROFILE_NAME),
            Some(named_selection())
        );
        for generic in GenericProfile::ALL {
            assert_eq!(
                ProfileSelection::from_profile_name(generic.id()),
                Some(ProfileSelection::Generic(*generic))
            );
        }
        // An unknown profile name is None, not a default. A default here would be the
        // whole milestone's defect: an unrecognised profile silently becoming a
        // permissive one.
        for unknown in [
            "",
            "THIRD_PARTY_NATIVE_MINIMAL_V1",
            "third_party_native_minimal_v2",
            "third_party_native_minimal_v1x",
            "Local",
            "nonexistent",
        ] {
            assert_eq!(
                ProfileSelection::from_profile_name(unknown),
                None,
                "{unknown:?} must not resolve"
            );
        }
    }

    // -----------------------------------------------------------------------
    // Precedence: one pair per adjacent stage
    // -----------------------------------------------------------------------

    /// Nothing between the gate's stages has a side effect, so the ordering is a
    /// **precedence** claim. The only fixture that pins one is an input failing *both*
    /// checks plus a control, the same object, failing only the later one.
    ///
    /// Eight pairs, one per adjacent stage boundary.
    #[test]
    fn every_adjacent_stage_boundary_has_a_precedence_pair() {
        // Each row: a mutation failing the EARLIER stage and the later one, the id the
        // earlier stage must report, and a mutation failing only the later one with the
        // id it must then report.
        type Mutate = fn(&mut SandboxConformanceArtifact);

        let pairs: Vec<(&str, Mutate, &str, Mutate, &str)> = vec![
            (
                "name before version",
                |a| {
                    a.profile_name = "wrong".into();
                    a.profile_version = "9.9.9".into();
                },
                "third_party_native_profile_name_mismatch",
                |a| a.profile_version = "9.9.9".into(),
                "third_party_native_profile_version_mismatch",
            ),
            (
                "version before os",
                |a| {
                    a.profile_version = "9.9.9".into();
                    a.os = ConformanceOs::Windows;
                },
                "third_party_native_profile_version_mismatch",
                |a| a.os = ConformanceOs::Windows,
                "third_party_native_os_mismatch",
            ),
            (
                "os before kernel build",
                |a| {
                    a.os = ConformanceOs::Windows;
                    a.kernel_build = "0.0.0".into();
                },
                "third_party_native_os_mismatch",
                |a| a.kernel_build = "0.0.0".into(),
                "third_party_native_kernel_build_mismatch",
            ),
            (
                "kernel build before result",
                |a| {
                    a.kernel_build = "0.0.0".into();
                    a.result = ConformanceResult::Fail;
                },
                "third_party_native_kernel_build_mismatch",
                |a| a.result = ConformanceResult::Fail,
                "third_party_native_conformance_result_not_pass",
            ),
            (
                "result before expiry",
                |a| {
                    a.result = ConformanceResult::Fail;
                    a.expires_at = "2000-01-01T00:00:00Z".into();
                },
                "third_party_native_conformance_result_not_pass",
                |a| a.expires_at = "2000-01-01T00:00:00Z".into(),
                "third_party_native_conformance_artifact_expired",
            ),
            (
                "expiry before staleness",
                |a| {
                    a.expires_at = "2000-01-01T00:00:00Z".into();
                    a.produced_at = "1999-01-01T00:00:00Z".into();
                },
                "third_party_native_conformance_artifact_expired",
                |a| a.produced_at = "1999-01-01T00:00:00Z".into(),
                "third_party_native_conformance_artifact_stale",
            ),
            (
                "staleness before suite acceptance",
                |a| {
                    a.produced_at = "1999-01-01T00:00:00Z".into();
                    a.test_suite_digest = "sha256:never".into();
                },
                "third_party_native_conformance_artifact_stale",
                |a| a.test_suite_digest = "sha256:never".into(),
                "third_party_native_test_suite_not_accepted",
            ),
            (
                "suite acceptance before impl digest",
                |a| {
                    a.test_suite_digest = "sha256:never".into();
                    a.sandbox_impl_digest = "sha256:other".into();
                },
                "third_party_native_test_suite_not_accepted",
                |a| a.sandbox_impl_digest = "sha256:other".into(),
                "third_party_native_sandbox_impl_digest_mismatch",
            ),
        ];

        let mut pinned = Vec::new();
        for (label, both, earlier_id, later_only, later_id) in pairs {
            // The input failing BOTH checks must report the EARLIER one.
            let both_refusal = gate_with(ConformanceOs::Linux, both)
                .err()
                .unwrap_or_else(|| panic!("{label}: the both-failing input must refuse"));
            assert_eq!(
                both_refusal.id(),
                earlier_id,
                "{label}: an input failing both checks must report the earlier refusal"
            );

            // THE CONTROL, one variable: the same object failing ONLY the later check must
            // report the later one. Without this cell the assertion above is satisfied by a
            // gate that only ever reports the earlier refusal — and that is exactly how a
            // precedence claim ships untested, which this campaign did five times.
            let later_refusal = gate_with(ConformanceOs::Linux, later_only)
                .err()
                .unwrap_or_else(|| panic!("{label}: the later-only input must refuse"));
            assert_eq!(
                later_refusal.id(),
                later_id,
                "{label}: the later-only input must report the later refusal"
            );
            // And the two must DIFFER, or the pair distinguishes nothing.
            assert_ne!(
                both_refusal.id(),
                later_refusal.id(),
                "{label}: both cells reported the same refusal, so the pair is not a \
                 precedence fixture"
            );
            pinned.push(label);
        }
        // Every adjacent boundary in the gate's five stages is pinned. A count rather than a
        // floor: `>=` on a count is satisfied by the count after a deletion.
        assert_eq!(
            pinned.len(),
            8,
            "the precedence table lost a pair: {pinned:?}"
        );
    }

    /// The signature stage outranks **every** field stage, which is the whole of the
    /// spec's ordering claim expressed as a precedence. A badly-signed artifact that
    /// also fails each later condition must report the signature refusal.
    #[test]
    fn the_signature_stage_outranks_every_field_stage() {
        let mut hopeless = artifact_for(ConformanceOs::Linux);
        hopeless.profile_name = "wrong".into();
        hopeless.profile_version = "9.9.9".into();
        hopeless.os = ConformanceOs::Windows;
        hopeless.kernel_build = "0.0.0".into();
        hopeless.result = ConformanceResult::Fail;
        hopeless.expires_at = "2000-01-01T00:00:00Z".into();
        hopeless.produced_at = "1999-01-01T00:00:00Z".into();
        hopeless.test_suite_digest = "sha256:never".into();
        hopeless.sandbox_impl_digest = "sha256:other".into();

        let payload = hopeless.to_canonical_json();
        // Everything wrong AND the signature wrong.
        let refusal = gate_native_routing(
            &named_selection(),
            Some(UnverifiedArtifact::new(payload.clone(), [0u8; 64])),
            &policy_for(ConformanceOs::Linux),
            &host_for(ConformanceOs::Linux),
            now(),
        )
        .expect_err("must refuse");
        assert_eq!(
            refusal.id(),
            "conformance_artifact_signature_invalid",
            "the signature must be checked before any field"
        );

        // THE CONTROL, one variable: the same hopeless artifact correctly signed. Now the
        // first FIELD refusal speaks, which proves the signature stage was not simply the
        // only stage that can report anything.
        let refusal = gate_native_routing(
            &named_selection(),
            Some(UnverifiedArtifact::new(
                payload.clone(),
                sign_conformance_payload(&SEED, &payload),
            )),
            &policy_for(ConformanceOs::Linux),
            &host_for(ConformanceOs::Linux),
            now(),
        )
        .expect_err("must refuse");
        assert_eq!(refusal.id(), "third_party_native_profile_name_mismatch");
    }

    /// The selection stage outranks the artifact stage: an unaliased generic selection is
    /// refused even when no artifact was supplied at all, and even when one was supplied
    /// that is itself invalid.
    #[test]
    fn the_selection_stage_outranks_the_artifact_stage() {
        // Generic AND absent: the generic refusal wins.
        let refusal = gate_native_routing(
            &ProfileSelection::Generic(GenericProfile::Disabled),
            None,
            &policy_for(ConformanceOs::Linux),
            &host_for(ConformanceOs::Linux),
            now(),
        )
        .expect_err("must refuse");
        assert_eq!(refusal.id(), "third_party_native_generic_profile_rejected");

        // THE CONTROL, one variable: the NAMED selection with the same absent artifact
        // reports the absence. Without it the assertion above is consistent with a gate
        // that reports the generic refusal for every input.
        let refusal = gate_native_routing(
            &named_selection(),
            None,
            &policy_for(ConformanceOs::Linux),
            &host_for(ConformanceOs::Linux),
            now(),
        )
        .expect_err("must refuse");
        assert_eq!(
            refusal.id(),
            "third_party_native_conformance_artifact_absent"
        );
    }

    // -----------------------------------------------------------------------
    // The closed refusal set is reconciled
    // -----------------------------------------------------------------------

    /// Every refusal id this module declares must be *reachable by a fixture*, and every
    /// fixture's id must be declared. A declaration with no fixture is a published
    /// constant masquerading as a check.
    #[test]
    fn every_declared_refusal_id_is_reached_by_a_fixture() {
        let reached: Vec<&'static str> = vec![
            GateRefusal::ArtifactAbsent.id(),
            GateRefusal::HostOsUnknown.id(),
            GateRefusal::GenericProfileNotAliased {
                requested: GenericProfile::Local,
            }
            .id(),
            GateRefusal::ProfileNameMismatch {
                expected: THIRD_PARTY_PROFILE_NAME,
                found: String::new(),
            }
            .id(),
            GateRefusal::ProfileVersionMismatch {
                expected: String::new(),
                found: String::new(),
            }
            .id(),
            GateRefusal::OsMismatch {
                host: ConformanceOs::Linux,
                found: ConformanceOs::Windows,
            }
            .id(),
            GateRefusal::KernelBuildMismatch {
                host: String::new(),
                found: String::new(),
            }
            .id(),
            GateRefusal::ResultNotPass.id(),
            GateRefusal::TimestampUnparseable {
                field: "expires_at",
                value: String::new(),
            }
            .id(),
            GateRefusal::Expired {
                expires_at: now(),
                now: now(),
            }
            .id(),
            GateRefusal::ProducedInTheFuture {
                produced_at: now(),
                now: now(),
            }
            .id(),
            GateRefusal::StaleBeyondMaxAge {
                age_millis: 0,
                max_age_millis: 0,
            }
            .id(),
            GateRefusal::TestSuiteNotAccepted {
                digest: String::new(),
            }
            .id(),
            GateRefusal::SuiteLacksRequiredDenials {
                digest: String::new(),
                missing: Vec::new(),
            }
            .id(),
            GateRefusal::MechanismIsNotAStructuralBoundary {
                mechanism: IsolationMechanism::WindowsJobObjectOnly,
            }
            .id(),
            GateRefusal::MechanismNotPermittedOnOs {
                mechanism: IsolationMechanism::MacosAppSandbox,
                os: ConformanceOs::Linux,
            }
            .id(),
            GateRefusal::SandboxImplDigestMismatch {
                deployed: String::new(),
                attested: String::new(),
            }
            .id(),
        ];
        assert_eq!(
            reached,
            GateRefusal::OWN_IDS,
            "OWN_IDS must list every arm's id, in declaration order"
        );
        // The signature stage's ids are deliberately NOT in OWN_IDS: they belong to the
        // signature refusal's own list, and the delegation is what keeps the two stages
        // distinguishable.
        for signature_id in SignatureRefusal::ALL_IDS {
            assert!(
                !GateRefusal::OWN_IDS.contains(signature_id),
                "{signature_id} is declared twice"
            );
            // But it IS reachable through the wrapper, which is the half that makes the
            // delegation a design rather than an omission.
            assert_eq!(
                GateRefusal::Signature(SignatureRefusal::Invalid).id(),
                "conformance_artifact_signature_invalid"
            );
        }
        // Unique, and every one leads with its own id in Display.
        let mut sorted = GateRefusal::OWN_IDS.to_vec();
        let before = sorted.len();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), before, "duplicate refusal ids");
        assert_eq!(before, 17);
    }

    #[test]
    fn every_refusal_leads_with_its_own_id() {
        let samples = vec![
            GateRefusal::ArtifactAbsent,
            GateRefusal::HostOsUnknown,
            GateRefusal::GenericProfileNotAliased {
                requested: GenericProfile::Devcontainer,
            },
            GateRefusal::ResultNotPass,
            GateRefusal::Expired {
                expires_at: now(),
                now: now(),
            },
            GateRefusal::MechanismIsNotAStructuralBoundary {
                mechanism: IsolationMechanism::WindowsJobObjectOnly,
            },
            GateRefusal::SuiteLacksRequiredDenials {
                digest: "d".into(),
                missing: vec![DemonstratedDenial::LoopbackReach],
            },
        ];
        for refusal in samples {
            let rendered = refusal.to_string();
            assert!(
                rendered.starts_with(refusal.id()),
                "{rendered} does not lead with {}",
                refusal.id()
            );
        }
        // The delegating arm leads with the INNER id, which is the point of delegating.
        let delegated = GateRefusal::Signature(SignatureRefusal::Invalid);
        assert!(delegated.to_string().starts_with("conformance_artifact_signature_invalid"));
    }

    /// An empty trust root refuses every artifact. The fail-closed direction of a
    /// misconfiguration, asserted rather than assumed — an operator who has configured
    /// no keys must not get native routing by default.
    #[test]
    fn a_policy_with_no_keys_refuses_every_artifact() {
        let policy = GrantRouterPolicy {
            max_artifact_age_millis: 30 * DAY,
            ..GrantRouterPolicy::empty()
        }
        .accepting(AcceptedSuite::fully_covering(
            SUITE,
            IsolationMechanism::LinuxNamespacesSeccompLandlock,
        ));
        let refusal = gate_native_routing(
            &named_selection(),
            Some(sign(&artifact_for(ConformanceOs::Linux))),
            &policy,
            &host_for(ConformanceOs::Linux),
            now(),
        )
        .expect_err("an empty trust root must refuse");
        assert_eq!(refusal.id(), "conformance_trust_root_empty");
        assert!(policy.trust_root.is_empty());
    }

    /// `GrantRouterPolicy::empty()` is the maximally refusing policy, which is the
    /// correct thing for an un-configured operator. Every field's emptiness is asserted,
    /// because "empty" is the claim the fail-closed argument rests on.
    #[test]
    fn the_empty_policy_refuses_everything() {
        let policy = GrantRouterPolicy::empty();
        assert!(policy.trust_root.is_empty());
        assert!(policy.accepted_suites.is_empty());
        assert!(policy.profile_aliases.is_empty());
        assert!(policy.fallbacks.is_empty());
        assert_eq!(policy.max_artifact_age_millis, 0);
        let decision = route_third_party_grant(
            &named_selection(),
            Some(sign(&artifact_for(ConformanceOs::Linux))),
            &policy,
            &host_for(ConformanceOs::Linux),
            now(),
        );
        assert!(!decision.is_native());
        assert!(matches!(decision, RoutingDecision::Refuse { .. }));
    }

    /// An unparseable timestamp refuses rather than defaulting to the epoch, which
    /// would read as "expired" by accident on `expires_at` and as "ancient but not
    /// future" on `produced_at`.
    #[test]
    fn an_unparseable_timestamp_refuses_naming_its_field() {
        for (field, mutate) in [
            (
                "expires_at",
                (|a: &mut SandboxConformanceArtifact| a.expires_at = "whenever".into())
                    as fn(&mut SandboxConformanceArtifact),
            ),
            ("produced_at", |a: &mut SandboxConformanceArtifact| {
                a.produced_at = "whenever".into()
            }),
        ] {
            let refusal = gate_with(ConformanceOs::Linux, mutate)
                .err()
                .unwrap_or_else(|| panic!("{field} unparseable must refuse"));
            assert_eq!(refusal.id(), "third_party_native_timestamp_unparseable");
            // The refusal must NAME the field, so an operator knows which timestamp to fix.
            assert!(refusal.to_string().contains(field), "{refusal}");
        }
    }

    /// The gate has no side effect, so it is safe to call on a hostile artifact — which
    /// is what makes the precedence fixtures above legitimate. Asserted by calling it
    /// with every field hostile and checking the policy and host are unchanged.
    #[test]
    fn the_gate_mutates_neither_the_policy_nor_the_host_facts() {
        let policy = policy_for(ConformanceOs::Linux);
        let host = host_for(ConformanceOs::Linux);
        let before_suites = policy.accepted_suites.clone();
        let before_host = host.clone();
        let mut hostile = artifact_for(ConformanceOs::Linux);
        hostile.profile_name = "x".repeat(1000);
        hostile.kernel_build = "y".repeat(1000);
        let _ = gate_native_routing(
            &named_selection(),
            Some(sign(&hostile)),
            &policy,
            &host,
            now(),
        );
        assert_eq!(policy.accepted_suites, before_suites);
        assert_eq!(host, before_host);
    }

    // -----------------------------------------------------------------------
    // Department SaaS Connectors M8: `_v2` for an approved connector call only
    // -----------------------------------------------------------------------

    use crate::conformance::{THIRD_PARTY_PROFILE_V2_NAME, THIRD_PARTY_PROFILE_V2_VERSION};

    /// A passing artifact of `profile`, otherwise identical to [`artifact_for`]'s.
    fn artifact_of(profile: ThirdPartyProfile) -> SandboxConformanceArtifact {
        let mut artifact = artifact_for(ConformanceOs::Linux);
        artifact.profile_name = profile.name().to_string();
        artifact.profile_version = profile.version().to_string();
        artifact
    }

    fn approved_call(frozen_binding_count: usize) -> ConfinementSubject {
        ConfinementSubject::ApprovedConnectorCall {
            frozen_binding_count,
        }
    }

    /// The router's rule (Sandbox-Profiles.md, the M8 note; TPWI rule 7): `_v2` only for
    /// an approved call of a session whose frozen binding list is not empty, `_v1` for
    /// the session itself. Swept over binding counts on both sides of the boundary.
    #[test]
    fn an_approved_connector_call_that_binds_a_credential_selects_v2() {
        for count in [1usize, 2, 7, usize::MAX] {
            let selection = select_third_party_confinement(approved_call(count));
            match &selection {
                ProfileSelection::ThirdPartyNativeMinimalV2(call) => {
                    assert_eq!(call.version(), THIRD_PARTY_PROFILE_V2_VERSION);
                }
                other => {
                    panic!("{count} bindings: an approved call must select _v2, got {other:?}")
                }
            }
            assert_eq!(approved_call(count).profile(), ThirdPartyProfile::MinimalV2);
        }
    }

    /// The other half of the rule, and the half that keeps the connector listener away
    /// from the session: the session's own confinement is `_v1`, and so is an approved
    /// call of a session that binds no connector credential.
    #[test]
    fn a_third_party_session_selects_v1_and_never_v2() {
        assert_eq!(
            select_third_party_confinement(ConfinementSubject::Session),
            named_selection()
        );
        assert_eq!(
            ConfinementSubject::Session.profile(),
            ThirdPartyProfile::MinimalV1
        );
        assert!(!ConfinementSubject::Session.needs_the_connector_listener());
        // The boundary: zero bindings is `_v1`, one is `_v2` (the previous test).
        assert_eq!(
            select_third_party_confinement(approved_call(0)),
            named_selection()
        );
        assert!(!approved_call(0).needs_the_connector_listener());
    }

    /// Configuration never selects `_v2`: the configured name does not resolve, and a
    /// generic alias resolves to `_v1`'s name whatever version it carries, so even an
    /// alias naming `_v2`'s version is refused against a `_v2` artifact.
    #[test]
    fn configuration_never_selects_v2() {
        assert_eq!(
            ProfileSelection::from_profile_name(THIRD_PARTY_PROFILE_V2_NAME),
            None
        );
        let aliased = policy_for(ConformanceOs::Linux).aliasing(
            GenericProfile::Local,
            GenericProfileAlias {
                profile_version: THIRD_PARTY_PROFILE_V2_VERSION.to_string(),
            },
        );
        let refusal = gate_native_routing(
            &ProfileSelection::Generic(GenericProfile::Local),
            Some(sign(&artifact_of(ThirdPartyProfile::MinimalV2))),
            &aliased,
            &host_for(ConformanceOs::Linux),
            now(),
        )
        .expect_err("an alias must never stand for _v2");
        assert_eq!(
            refusal,
            GateRefusal::ProfileNameMismatch {
                expected: THIRD_PARTY_PROFILE_NAME,
                found: THIRD_PARTY_PROFILE_V2_NAME.to_string(),
            }
        );
        // The control: an alias naming `_v1`'s version admits `_v1`'s artifact.
        let aliased_v1 = policy_for(ConformanceOs::Linux).aliasing(
            GenericProfile::Local,
            GenericProfileAlias {
                profile_version: THIRD_PARTY_PROFILE_VERSION.to_string(),
            },
        );
        let witness = gate_native_routing(
            &ProfileSelection::Generic(GenericProfile::Local),
            Some(sign(&artifact_of(ThirdPartyProfile::MinimalV1))),
            &aliased_v1,
            &host_for(ConformanceOs::Linux),
            now(),
        )
        .expect("an alias to _v1 with a passing _v1 artifact is admitted");
        assert_eq!(witness.profile(), ThirdPartyProfile::MinimalV1);
    }

    /// The exact match on `profile_name` (gate condition 2) keeps the two artifacts
    /// apart: each artifact admits its own profile's selection and is refused for the
    /// other's, naming the selected profile. The full 2x2, so the diagonal is the
    /// positive control of the off-diagonal refusals.
    #[test]
    fn each_profile_is_admitted_only_by_its_own_artifact() {
        let session = select_third_party_confinement(ConfinementSubject::Session);
        let call = select_third_party_confinement(approved_call(1));
        for (selection, selected) in [
            (&session, ThirdPartyProfile::MinimalV1),
            (&call, ThirdPartyProfile::MinimalV2),
        ] {
            for presented in ThirdPartyProfile::ALL {
                let decision = gate_native_routing(
                    selection,
                    Some(sign(&artifact_of(*presented))),
                    &policy_for(ConformanceOs::Linux),
                    &host_for(ConformanceOs::Linux),
                    now(),
                );
                if *presented == selected {
                    let witness = decision.unwrap_or_else(|e| {
                        panic!("a passing {presented} artifact must admit {selected}: {e}")
                    });
                    assert_eq!(witness.profile(), selected);
                    assert_eq!(witness.profile_version(), selected.version());
                } else {
                    assert_eq!(
                        decision.expect_err("the other profile's artifact must refuse"),
                        GateRefusal::ProfileNameMismatch {
                            expected: selected.name(),
                            found: presented.name().to_string(),
                        },
                        "{presented} artifact presented for {selected}"
                    );
                }
            }
        }
    }

    /// A `_v2` artifact with `_v1`'s version (or the reverse) is still refused: the name
    /// matches, and the version compare is the selected profile's own.
    #[test]
    fn a_v2_artifact_must_carry_the_v2_version() {
        let call = select_third_party_confinement(approved_call(1));
        let mut artifact = artifact_of(ThirdPartyProfile::MinimalV2);
        artifact.profile_version = THIRD_PARTY_PROFILE_VERSION.to_string();
        let refusal = gate_native_routing(
            &call,
            Some(sign(&artifact)),
            &policy_for(ConformanceOs::Linux),
            &host_for(ConformanceOs::Linux),
            now(),
        )
        .expect_err("a _v2 artifact at _v1's version must refuse");
        assert_eq!(refusal.id(), "third_party_native_profile_version_mismatch");
    }

    /// An approved call that needs `_v2` without a passing, matching `_v2` artifact is
    /// REFUSED, even where the policy lists stronger executors for a session to fall
    /// back to: never run under `_v1`, outside the confinement, or elsewhere (TPWI rule
    /// 7). Every gate condition still applies to `_v2`, so a failing `_v2` artifact is
    /// one of the cases.
    #[test]
    fn an_approved_call_without_a_passing_v2_artifact_is_refused_and_never_falls_back() {
        let call = select_third_party_confinement(approved_call(1));
        let mut with_fallback = policy_for(ConformanceOs::Linux);
        with_fallback.fallbacks = StrongerExecutor::ALL.to_vec();
        let mut failing = artifact_of(ThirdPartyProfile::MinimalV2);
        failing.result = ConformanceResult::Fail;
        let cases: Vec<(&str, Option<UnverifiedArtifact>, &str)> = vec![
            (
                "absent",
                None,
                "third_party_native_conformance_artifact_absent",
            ),
            (
                "only a _v1 artifact",
                Some(sign(&artifact_of(ThirdPartyProfile::MinimalV1))),
                "third_party_native_profile_name_mismatch",
            ),
            (
                "a failing _v2 artifact",
                Some(sign(&failing)),
                "third_party_native_conformance_result_not_pass",
            ),
        ];
        for (case, artifact, id) in cases {
            match route_third_party_grant(
                &call,
                artifact,
                &with_fallback,
                &host_for(ConformanceOs::Linux),
                now(),
            ) {
                RoutingDecision::Refuse { refusal } => assert_eq!(refusal.id(), id, "{case}"),
                other => panic!("{case}: an approved call must be refused, got {other:?}"),
            }
        }
        // The positive control: the passing `_v2` artifact routes the call natively,
        // under a `_v2` witness.
        match route_third_party_grant(
            &call,
            Some(sign(&artifact_of(ThirdPartyProfile::MinimalV2))),
            &with_fallback,
            &host_for(ConformanceOs::Linux),
            now(),
        ) {
            RoutingDecision::Native(witness) => {
                assert_eq!(witness.profile(), ThirdPartyProfile::MinimalV2);
            }
            other => panic!("a passing _v2 artifact must admit the call, got {other:?}"),
        }
        // And the session's own routing is unchanged: the same policy falls a session
        // back to its stronger executor, so the refusal above is the `_v2` rule and not
        // a policy that cannot fall back.
        assert!(matches!(
            route_third_party_grant(
                &select_third_party_confinement(ConfinementSubject::Session),
                None,
                &with_fallback,
                &host_for(ConformanceOs::Linux),
                now(),
            ),
            RoutingDecision::FallBack { .. }
        ));
    }
}
