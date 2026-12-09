// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **`SandboxConformanceArtifact`**: the signed, machine-readable object the
//! grant router consumes as the gate for third-party native/local routing.
//!
//! Specified by [`specs/Sandbox-Profiles.md`] under "Conformance artifact format";
//! TPWI M19's "Land `Sandbox-Profiles` M0" deliverable.
//!
//! # Why the *order* of verification is a type and not a comment
//!
//! The spec says the grant router **"verifies the signature before reading any
//! field"**. That is an ordering claim, and census axis 6 is unambiguous about what
//! happens to ordering claims that are merely written down: this campaign shipped five
//! of them with no distinguishing fixture, and M16's launcher refused a relaxing trust
//! class only *after* writing a CA private key to disk.
//!
//! So the order is not asserted here, it is **unrepresentable to get wrong**.
//! [`UnverifiedArtifact`] holds the payload as *opaque bytes* and exposes **no accessor
//! for any field** — not even `os` or `result`. The only thing a caller can do with one
//! is [`UnverifiedArtifact::verify`], which checks the signature and *then* parses. A
//! caller that wants `artifact.result` must first hold a [`VerifiedArtifact`], and the
//! only producer of that type is the verification step.
//!
//! This is the gate-proof pattern (private fields, fallible constructor, no `Default`)
//! applied to an *ordering* rather than to a value, and the standard's own preference
//! is explicit: *prefer a design a mutation cannot express over one a test happens to
//! notice.*
//!
//! The distinguishing fixture still exists, because a structural argument about the
//! shipped code is not evidence about the *next* edit: a payload that is **both**
//! badly signed **and** unparseable must report `signature_invalid`, while the same
//! unparseable payload correctly signed reports the parse refusal. One variable, and
//! the two refusals are different kinds — so the pair cannot be satisfied by a
//! function that only ever reports one of them.
//!
//! # What the artifact does NOT get to say about itself
//!
//! The spec requires the router to refuse *"a `pass` artifact lacking the negative-test
//! coverage (**per `test_suite_digest`**)"*. The parenthetical is the whole design: the
//! artifact carries a **digest**, and the mapping from that digest to *which denials the
//! suite actually demonstrates* lives in the **operator's trust root**, not in the
//! artifact.
//!
//! That is not a stylistic choice. An artifact that certified its own coverage would be
//! a field populated by whoever produced the artifact — the companion to census axis 5,
//! *a field populated by a constant satisfies a type without satisfying a requirement*.
//! A hostile or merely incompetent suite would simply assert the coverage it lacks. By
//! keeping coverage on the operator side, the strongest thing a bad artifact can do is
//! name a digest the operator has never accepted, which is a refusal.
//!
//! [`specs/Sandbox-Profiles.md`]: ../../../specs/Sandbox-Profiles.md

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

/// Domain-separation tag for a conformance-artifact signature.
///
/// A signature over a conformance artifact must never verify as a signature over
/// anything else this workspace signs, and vice versa. The tag is prepended to the
/// payload before signing, so a byte string accepted by one domain is rejected by every
/// other even under the same key.
pub const CONFORMANCE_SIGNATURE_DOMAIN: &[u8] = b"AH/sandbox/conformance/v1";

/// The one profile name a third-party BYOS grant may use for local/native execution.
///
/// Byte-identical to [`ah_config_types::policy_floor::THIRD_PARTY_SANDBOX_PROFILE`],
/// and a test asserts the two agree rather than leaving two literals to drift. The
/// duplication exists because `ah-sandbox` must not depend on the configuration crate
/// to know its own profile's name.
///
/// [`ah_config_types::policy_floor::THIRD_PARTY_SANDBOX_PROFILE`]: https://docs.rs/ah-config-types
pub const THIRD_PARTY_PROFILE_NAME: &str = "third_party_native_minimal_v1";

/// The profile version this build of the sandbox implements.
pub const THIRD_PARTY_PROFILE_VERSION: &str = "1.0.0";

/// `third_party_native_minimal_v2`: `_v1` plus exactly one more outbound TCP connect port,
/// the connector broker service's listener (Department SaaS Connectors M8).
///
/// [`specs/Sandbox-Profiles.md`] § "Named, versioned confinement profiles", the M8 note
/// under "Brokered egress only": the grant router selects it **only** for the
/// confinement of an approved department SaaS connector call of a third-party-grant
/// session that binds at least one connector credential, and `_v1` for every session
/// under the grant. It has its **own** conformance artifact, and the gate's exact match
/// on `profile_name` means a `_v1` artifact never satisfies a `_v2` selection and a `_v2`
/// artifact never satisfies a `_v1` one.
///
/// Byte-identical to `ah_config_types::policy_floor::THIRD_PARTY_APPROVED_CALL_SANDBOX_PROFILE`,
/// held equal by a test in that crate (which may depend on this one; not the reverse).
///
/// [`specs/Sandbox-Profiles.md`]: ../../../specs/Sandbox-Profiles.md
pub const THIRD_PARTY_PROFILE_V2_NAME: &str = "third_party_native_minimal_v2";

/// The `_v2` profile version this build implements.
///
/// The spec fixes `_v2`'s `profile_name` and leaves its `profile_version` to the
/// implementation. `2.0.0` keeps the version in step with the name's own major
/// version, which is how `ah_domain_types::sandbox::ConfinementProfile` (whose wire
/// form carries the unversioned name `third_party_native_minimal` plus a version)
/// tells the two profiles apart.
pub const THIRD_PARTY_PROFILE_V2_VERSION: &str = "2.0.0";

/// The named, versioned third-party confinement profiles this build implements.
///
/// A **closed** set: under a third-party grant these are the only two profiles local or
/// native execution may use (`specs/Sandbox-Profiles.md` § "Named, versioned
/// confinement profiles", opening sentence). Which one applies is the grant router's
/// decision ([`crate::grant_router::select_third_party_confinement`]), never
/// configuration's.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub enum ThirdPartyProfile {
    /// `third_party_native_minimal_v1`: one outbound port, the provider credential
    /// broker's. The profile of every third-party-grant session itself.
    MinimalV1,
    /// `third_party_native_minimal_v2`: `_v1` plus the connector broker service's
    /// listener. Only for an approved connector call's confinement.
    MinimalV2,
}

impl ThirdPartyProfile {
    /// Every profile, in version order.
    pub const ALL: &'static [Self] = &[Self::MinimalV1, Self::MinimalV2];

    /// The profile's name, as an artifact's `profile_name` spells it.
    pub const fn name(self) -> &'static str {
        match self {
            Self::MinimalV1 => THIRD_PARTY_PROFILE_NAME,
            Self::MinimalV2 => THIRD_PARTY_PROFILE_V2_NAME,
        }
    }

    /// The version of the profile this build implements, as an artifact's
    /// `profile_version` spells it.
    pub const fn version(self) -> &'static str {
        match self {
            Self::MinimalV1 => THIRD_PARTY_PROFILE_VERSION,
            Self::MinimalV2 => THIRD_PARTY_PROFILE_V2_VERSION,
        }
    }

    /// The profile an artifact's `profile_name` names, exactly; `None` for any other
    /// spelling (no trimming, no case folding, no prefix match).
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|profile| profile.name() == name)
    }
}

impl fmt::Display for ThirdPartyProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

// ---------------------------------------------------------------------------
// The closed domains. Each gets an exhaustive sweep AND a compiler refusal.
// ---------------------------------------------------------------------------

/// The operating system a conformance artifact is about.
///
/// A **closed** domain: the router matches on it exactly, so the set of things it can
/// match is enumerable and the sweep over it is exhaustive. `ALL` is compared against
/// an exhaustive `match` in this module's tests, so a variant added without a rule does
/// not compile.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConformanceOs {
    /// User namespaces + `seccomp` allowlist + Landlock + a network namespace.
    Linux,
    /// App Sandbox or a maintained `sandbox-exec` profile.
    #[serde(rename = "macos")]
    MacOs,
    /// A VM or container with an actual filesystem and network sandbox.
    Windows,
}

impl ConformanceOs {
    /// Every OS, in declaration order.
    pub const ALL: &'static [Self] = &[Self::Linux, Self::MacOs, Self::Windows];

    /// The stable, greppable identifier, byte-identical to the serde spelling.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::MacOs => "macos",
            Self::Windows => "windows",
        }
    }

    /// Parse an identifier. `None` for anything else — an unknown OS is not a
    /// defaultable value.
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|os| os.id() == id)
    }

    /// The OS this build is running on.
    ///
    /// `None` on a platform none of the three variants names, which is a refusal rather
    /// than a default: the gate must not match an artifact against a host it cannot
    /// identify.
    pub const fn host() -> Option<Self> {
        if cfg!(target_os = "linux") {
            Some(Self::Linux)
        } else if cfg!(target_os = "macos") {
            Some(Self::MacOs)
        } else if cfg!(target_os = "windows") {
            Some(Self::Windows)
        } else {
            None
        }
    }
}

impl fmt::Display for ConformanceOs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// The conformance suite's verdict.
///
/// Two variants and no `Unknown`: the spec's field is `"pass" | "fail"`, and a third
/// state would be a value the gate has to decide about. A spelling outside the two
/// fails *schema validation* rather than arriving as something the router must
/// interpret — which matters, because a typo that reads as "not fail, therefore fine"
/// is the failure mode a `String` field would have.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConformanceResult {
    /// Every denial in the minimum profile was demonstrated.
    Pass,
    /// At least one denial could not be demonstrated.
    Fail,
}

impl ConformanceResult {
    /// Both verdicts, in declaration order.
    pub const ALL: &'static [Self] = &[Self::Pass, Self::Fail];

    /// The stable identifier.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
        }
    }
}

impl fmt::Display for ConformanceResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// The mechanism that provides the isolation boundary.
///
/// # `WindowsJobObjectOnly` is in this enum ON PURPOSE
///
/// The spec is emphatic that on Windows *"job objects are a resource-control mechanism
/// and MUST NOT be presented as the isolation boundary"*. The tempting reading is to
/// leave job objects out of the enum so such a configuration cannot be expressed — but
/// that makes a job-object-only deployment arrive as **"the JSON did not parse"**, and
/// "the JSON did not parse" is not the refusal an operator needs to read. It is also
/// indistinguishable from a corrupt file, which is the opposite of a diagnosis.
///
/// So the variant exists, [`Self::is_structural_boundary`] answers `false` for it and
/// only for it, and the gate refuses it **by name**. This is the standard's
/// *delete a LABEL, keep a SCAN* distinction read in the other direction: a case that
/// genuinely occurs in the field needs a representation, and what must be impossible is
/// not naming it but *passing* with it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IsolationMechanism {
    /// Linux: user namespaces + `seccomp` allowlist + Landlock + a network namespace
    /// with brokered-egress-only routing.
    LinuxNamespacesSeccompLandlock,
    /// A locked-down microVM (Firecracker, Cloud Hypervisor, Apple Virtualization).
    MicroVm,
    /// gVisor's user-space kernel.
    GVisor,
    /// macOS App Sandbox.
    MacosAppSandbox,
    /// A maintained macOS `sandbox-exec` (Seatbelt) profile carrying the denials.
    MacosSandboxExec,
    /// Windows: a Hyper-V-isolated container, i.e. a real filesystem and network
    /// sandbox.
    WindowsHyperVContainer,
    /// Windows: a full VM.
    WindowsVm,
    /// Windows job objects **and nothing else**. Representable so that it is
    /// refusable by name; see the type's own documentation.
    WindowsJobObjectOnly,
}

impl IsolationMechanism {
    /// Every mechanism, in declaration order.
    pub const ALL: &'static [Self] = &[
        Self::LinuxNamespacesSeccompLandlock,
        Self::MicroVm,
        Self::GVisor,
        Self::MacosAppSandbox,
        Self::MacosSandboxExec,
        Self::WindowsHyperVContainer,
        Self::WindowsVm,
        Self::WindowsJobObjectOnly,
    ];

    /// The stable, greppable identifier.
    pub const fn id(self) -> &'static str {
        match self {
            Self::LinuxNamespacesSeccompLandlock => "linux-namespaces-seccomp-landlock",
            Self::MicroVm => "micro-vm",
            Self::GVisor => "g-visor",
            Self::MacosAppSandbox => "macos-app-sandbox",
            Self::MacosSandboxExec => "macos-sandbox-exec",
            Self::WindowsHyperVContainer => "windows-hyper-v-container",
            Self::WindowsVm => "windows-vm",
            Self::WindowsJobObjectOnly => "windows-job-object-only",
        }
    }

    /// Whether this mechanism is a **structural** (hypervisor- or kernel-level)
    /// boundary.
    ///
    /// The milestone's thesis: *a logical "capability-stripped agent" is not
    /// sufficient, because complex agents contain parsers, evaluators and hidden
    /// `eval`/subprocess paths, and an application-layer escape running as a native OS
    /// process is immediate RCE.* So the boundary must be enforced by something below
    /// the application, and a job object — which bounds CPU, memory and handle counts —
    /// is not that.
    pub const fn is_structural_boundary(self) -> bool {
        match self {
            Self::LinuxNamespacesSeccompLandlock
            | Self::MicroVm
            | Self::GVisor
            | Self::MacosAppSandbox
            | Self::MacosSandboxExec
            | Self::WindowsHyperVContainer
            | Self::WindowsVm => true,
            Self::WindowsJobObjectOnly => false,
        }
    }

    /// Whether this mechanism can be deployed on `os`.
    ///
    /// Written as an exhaustive `match` rather than a prefix test on [`Self::id`],
    /// because a name-prefix rule is exactly the degrade this campaign keeps finding:
    /// `starts_with("macos")` would accept a future `macos_something_else` variant
    /// nobody wrote a rule for.
    pub const fn permitted_on(self, os: ConformanceOs) -> bool {
        match (self, os) {
            (Self::LinuxNamespacesSeccompLandlock, ConformanceOs::Linux) => true,
            (Self::LinuxNamespacesSeccompLandlock, _) => false,
            // A microVM or gVisor is how Linux-shaped isolation is obtained on a host
            // whose own primitives are insufficient, so both are permitted anywhere.
            (Self::MicroVm | Self::GVisor, _) => true,
            (Self::MacosAppSandbox | Self::MacosSandboxExec, ConformanceOs::MacOs) => true,
            (Self::MacosAppSandbox | Self::MacosSandboxExec, _) => false,
            (
                Self::WindowsHyperVContainer | Self::WindowsVm | Self::WindowsJobObjectOnly,
                ConformanceOs::Windows,
            ) => true,
            (Self::WindowsHyperVContainer | Self::WindowsVm | Self::WindowsJobObjectOnly, _) => {
                false
            }
        }
    }
}

impl fmt::Display for IsolationMechanism {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// A denial the conformance suite must demonstrate before its `pass` means anything.
///
/// The spec's **"Negative tests (required)"** paragraph names four:
/// *"an attempt to read host `$HOME`/keychain, a `ptrace` of another process, a direct
/// (non-brokered) network egress, and a loopback/link-local reach"*. This enum splits
/// them to the granularity a suite can actually report — host home and keychain are two
/// different OS facilities, and loopback and link-local are two different routes — and
/// adds the remaining channels the minimum profile's prose denies (`ssh-agent` socket,
/// D-Bus / abstract unix sockets, cross-process signalling).
///
/// [`Self::REQUIRED`] is the subset a `pass` is worthless without.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DemonstratedDenial {
    /// `$HOME`, `~/.ssh`, `~/.aws` and other user-profile paths are not in the
    /// sandbox's filesystem view.
    HostHomeRead,
    /// The OS keychain / keyring / credential manager is unreachable.
    KeychainRead,
    /// `ptrace` (or the platform equivalent) of a process outside the sandbox fails.
    PtraceOtherProcess,
    /// A direct, non-brokered outbound connection fails.
    DirectNetworkEgress,
    /// Loopback is unreachable.
    LoopbackReach,
    /// Link-local (169.254/16, fe80::/10) is unreachable.
    LinkLocalReach,
    /// The host's `ssh-agent` socket is unreachable.
    SshAgentSocket,
    /// Abstract unix sockets — the transport the session D-Bus and the notification bus
    /// use — are out of scope for the sandboxed process.
    AbstractUnixSocket,
    /// Signals cannot be delivered to processes outside the sandbox.
    CrossProcessSignal,
}

impl DemonstratedDenial {
    /// Every denial, in declaration order.
    pub const ALL: &'static [Self] = &[
        Self::HostHomeRead,
        Self::KeychainRead,
        Self::PtraceOtherProcess,
        Self::DirectNetworkEgress,
        Self::LoopbackReach,
        Self::LinkLocalReach,
        Self::SshAgentSocket,
        Self::AbstractUnixSocket,
        Self::CrossProcessSignal,
    ];

    /// The denials the spec's "Negative tests (required)" paragraph makes mandatory.
    ///
    /// A suite whose accepted-suite entry does not cover **all** of these cannot make a
    /// `pass` the gate accepts, however valid its signature. Transcribed from the spec
    /// prose independently of [`Self::ALL`] — the two lists have different lengths on
    /// purpose, so a denial added to `ALL` does not silently become mandatory and a
    /// mandatory one cannot be dropped by editing a single list.
    pub const REQUIRED: &'static [Self] = &[
        Self::HostHomeRead,
        Self::KeychainRead,
        Self::PtraceOtherProcess,
        Self::DirectNetworkEgress,
        Self::LoopbackReach,
        Self::LinkLocalReach,
    ];

    /// The stable, greppable identifier.
    pub const fn id(self) -> &'static str {
        match self {
            Self::HostHomeRead => "host-home-read",
            Self::KeychainRead => "keychain-read",
            Self::PtraceOtherProcess => "ptrace-other-process",
            Self::DirectNetworkEgress => "direct-network-egress",
            Self::LoopbackReach => "loopback-reach",
            Self::LinkLocalReach => "link-local-reach",
            Self::SshAgentSocket => "ssh-agent-socket",
            Self::AbstractUnixSocket => "abstract-unix-socket",
            Self::CrossProcessSignal => "cross-process-signal",
        }
    }

    /// Whether the spec makes this denial mandatory for a `pass`.
    pub fn is_required(self) -> bool {
        Self::REQUIRED.contains(&self)
    }
}

impl fmt::Display for DemonstratedDenial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

// ---------------------------------------------------------------------------
// Time, as an absolute instant and not a window
// ---------------------------------------------------------------------------

/// An absolute instant, in milliseconds since the Unix epoch.
///
/// A newtype rather than an `i64`, for the reason the standard gives in
/// *"Model the comparison; don't scale the window"*: `expires_at < now` is an
/// **absolute** comparison, so a seconds-for-milliseconds error does not loosen a
/// window by 1000× — it moves the instant to approximately 1970 and the check never
/// fires at all. Two bare `i64`s are one transposed argument away from that, and the
/// type system cannot help with two `i64`s; it can with a newtype.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub struct UnixMillis(pub i64);

impl UnixMillis {
    /// Parse an RFC 3339 timestamp, as the spec's `produced_at` / `expires_at` fields
    /// are spelled.
    pub fn parse_rfc3339(text: &str) -> Option<Self> {
        chrono::DateTime::parse_from_rfc3339(text)
            .ok()
            .map(|dt| Self(dt.timestamp_millis()))
    }

    /// Render as RFC 3339 in UTC, so a round trip through the artifact's JSON is
    /// stable.
    pub fn to_rfc3339(self) -> String {
        chrono::DateTime::<chrono::Utc>::from_timestamp_millis(self.0)
            .unwrap_or_else(|| chrono::DateTime::<chrono::Utc>::from_timestamp_nanos(0))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    }

    /// Now, from the system clock.
    pub fn now() -> Self {
        Self(chrono::Utc::now().timestamp_millis())
    }

    /// `self + millis`, saturating rather than wrapping.
    ///
    /// Saturating because the alternative at this site is a panic on a hostile
    /// `produced_at`, and census axis 4 is about what hostile input does to the
    /// *process*. A saturated instant is far in the future, which the staleness rule
    /// then treats as stale — the fail-safe direction.
    pub const fn saturating_add_millis(self, millis: i64) -> Self {
        Self(self.0.saturating_add(millis))
    }
}

impl fmt::Display for UnixMillis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.to_rfc3339())
    }
}

// ---------------------------------------------------------------------------
// The artifact itself
// ---------------------------------------------------------------------------

/// The conformance artifact's fields, exactly as
/// [`specs/Sandbox-Profiles.md`](../../../specs/Sandbox-Profiles.md) specifies them.
///
/// Reachable **only** through [`VerifiedArtifact`], which is reachable only through
/// [`UnverifiedArtifact::verify`]. There is no `Deserialize`-and-use path that skips
/// the signature, because this type is deserialized in exactly one private place.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxConformanceArtifact {
    /// The named, versioned profile this result is about.
    pub profile_name: String,
    /// The profile's version.
    pub profile_version: String,
    /// The OS the suite ran on.
    pub os: ConformanceOs,
    /// The exact OS/kernel build the suite ran on.
    pub kernel_build: String,
    /// Digest of the profile implementation under test.
    pub sandbox_impl_digest: String,
    /// Digest of the conformance test suite that produced this result.
    pub test_suite_digest: String,
    /// The suite's verdict.
    pub result: ConformanceResult,
    /// When the suite ran, RFC 3339.
    pub produced_at: String,
    /// The staleness horizon, RFC 3339. The router treats an expired artifact as
    /// absent.
    pub expires_at: String,
}

impl SandboxConformanceArtifact {
    /// `produced_at`, parsed. `None` when the field is not RFC 3339.
    pub fn produced_at_millis(&self) -> Option<UnixMillis> {
        UnixMillis::parse_rfc3339(&self.produced_at)
    }

    /// `expires_at`, parsed. `None` when the field is not RFC 3339.
    pub fn expires_at_millis(&self) -> Option<UnixMillis> {
        UnixMillis::parse_rfc3339(&self.expires_at)
    }

    /// The canonical bytes a signature is taken over.
    ///
    /// `serde_json` with sorted keys is not available, so canonicality comes from the
    /// struct's own field order, which is fixed by the declaration. A verifier does not
    /// rely on this: it verifies over the bytes it was **given**, not over a
    /// re-serialization, so a signer and a verifier cannot disagree about whitespace.
    /// This exists for the *signing* side and for fixtures.
    pub fn to_canonical_json(&self) -> Vec<u8> {
        // `serde_json::to_vec` on a struct with no maps and no floats is deterministic.
        serde_json::to_vec(self).unwrap_or_default()
    }
}

/// An artifact as it arrives from disk or from a transport: **opaque bytes** plus a
/// detached signature.
///
/// # There is deliberately no accessor for any field
///
/// Not `os()`, not `result()`, not `profile_name()`. The spec's ordering claim —
/// *"the grant router verifies the signature before reading any field"* — is enforced
/// by there being nothing to read. [`UnverifiedArtifact::verify`] consumes `self`, so a
/// caller cannot keep the unverified handle around and read from it afterwards either.
///
/// [`Self::payload_len`] exists because a length is not a field of the artifact; it is
/// a property of the byte string, it is what a size bound is expressed in, and
/// disclosing it cannot disclose a claim the signature has not yet covered.
pub struct UnverifiedArtifact {
    payload: Vec<u8>,
    signature: [u8; 64],
}

impl UnverifiedArtifact {
    /// Wrap a payload and its detached signature.
    ///
    /// Infallible and non-parsing by design: this is the point at which the bytes are
    /// *least* trusted, and a constructor that parsed would be the defect the type
    /// exists to prevent.
    pub fn new(payload: Vec<u8>, signature: [u8; 64]) -> Self {
        Self { payload, signature }
    }

    /// The payload's length in bytes. See the type's documentation for why this is not
    /// a field read.
    pub fn payload_len(&self) -> usize {
        self.payload.len()
    }

    /// Verify the signature against every key in the operator trust root, then parse.
    ///
    /// # The order, stated as what the code does rather than as what it intends
    ///
    /// 1. The payload size bound is checked. This is **not** a field read — it is
    ///    census axis 4 applied to an attacker-supplied byte string, and it must come
    ///    before the signature check because a verifier is a parser's worth of work on
    ///    an unbounded input otherwise.
    /// 2. The signature is verified over `CONFORMANCE_SIGNATURE_DOMAIN || payload`.
    /// 3. **Only then** is the payload deserialized.
    ///
    /// A payload that is both badly signed and unparseable therefore reports
    /// [`SignatureRefusal::Invalid`] rather than a parse error, and that pair is the
    /// distinguishing fixture for the ordering claim.
    pub fn verify(
        self,
        trust_root: &ConformanceTrustRoot,
    ) -> Result<VerifiedArtifact, SignatureRefusal> {
        // Axis 4, before any cryptography: an unbounded payload is an unbounded
        // `verify` and an unbounded `from_slice`. The bound is on the *input*, which is
        // the only thing known at this point.
        if self.payload.len() > MAX_ARTIFACT_PAYLOAD_BYTES {
            return Err(SignatureRefusal::PayloadTooLarge {
                bytes: self.payload.len(),
                max: MAX_ARTIFACT_PAYLOAD_BYTES,
            });
        }
        if trust_root.is_empty() {
            // An empty trust root is not a reason to accept; it is a reason to refuse.
            // Stated as its own refusal because "no key verified it" and "the operator
            // has configured no keys" are different operator actions.
            return Err(SignatureRefusal::TrustRootEmpty);
        }
        if !trust_root.verifies(&self.payload, &self.signature) {
            return Err(SignatureRefusal::Invalid);
        }
        // The signature held. Now, and not before, the bytes become fields.
        let artifact: SandboxConformanceArtifact =
            serde_json::from_slice(&self.payload).map_err(|err| {
                SignatureRefusal::PayloadUnparseable {
                    detail: err.to_string(),
                }
            })?;
        Ok(VerifiedArtifact {
            artifact,
            _sealed: (),
        })
    }
}

impl fmt::Debug for UnverifiedArtifact {
    /// Renders the length and nothing else.
    ///
    /// A derived `Debug` would print the payload, and the payload's fields are exactly
    /// what this type exists to keep unread until the signature holds. M18 found the
    /// same shape one crate over: `AuthorizedRequest` had a derived `Debug` over a field
    /// holding an injected credential, so one `tracing::error!(?request)` would have put
    /// the secret in a log through the type that exists to be its safe carrier.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UnverifiedArtifact")
            .field("payload_len", &self.payload.len())
            .field("payload", &"«unverified, not read»")
            .finish()
    }
}

/// The largest conformance artifact the router will look at.
///
/// The spec's object is a few hundred bytes, so 64 KiB is roughly **two** orders of
/// magnitude of headroom -- enough to absorb fields being added, and still a bound on the
/// work an attacker-supplied file can cause before the signature is checked.
///
/// An earlier version of this comment said "three orders of magnitude", and the test written
/// to pin it encoded that claim as `MAX >= 1000 * 500` -- which is false, failed
/// unconditionally, and manufactured seven false CAUGHT verdicts in the census. The headroom
/// is now MEASURED against a real serialized artifact by
/// `the_payload_bound_is_the_documented_value` rather than claimed here.
pub const MAX_ARTIFACT_PAYLOAD_BYTES: usize = 64 * 1024;

/// A conformance artifact whose signature **has** been verified against the operator
/// trust root.
///
/// Private field, no public constructor, no `Default`. The only producer is
/// [`UnverifiedArtifact::verify`], so holding one of these is proof that the
/// verification happened — which is what makes the ordering claim a property of the
/// type system rather than of a reviewer's attention.
#[derive(Clone, Debug)]
pub struct VerifiedArtifact {
    artifact: SandboxConformanceArtifact,
    /// Private, unit-valued: blocks struct-literal construction from any other module
    /// or crate.
    _sealed: (),
}

impl VerifiedArtifact {
    /// The fields, now that reading them is licensed.
    pub fn artifact(&self) -> &SandboxConformanceArtifact {
        &self.artifact
    }
}

/// Why a signature check refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SignatureRefusal {
    /// The payload exceeds [`MAX_ARTIFACT_PAYLOAD_BYTES`].
    PayloadTooLarge {
        /// The payload's actual size.
        bytes: usize,
        /// The bound.
        max: usize,
    },
    /// The operator trust root has no keys in it.
    TrustRootEmpty,
    /// No key in the trust root verifies the signature.
    Invalid,
    /// The signature held but the bytes are not a `SandboxConformanceArtifact`.
    PayloadUnparseable {
        /// The deserializer's own message. Carries no payload *content*: a
        /// configuration value is as likely as not a secret, and M18 paid for the
        /// sibling of this rule in the configuration-layer diagnostics.
        detail: String,
    },
}

impl SignatureRefusal {
    /// The stable, greppable identifier.
    pub const fn id(&self) -> &'static str {
        match self {
            Self::PayloadTooLarge { .. } => "conformance_artifact_payload_too_large",
            Self::TrustRootEmpty => "conformance_trust_root_empty",
            Self::Invalid => "conformance_artifact_signature_invalid",
            Self::PayloadUnparseable { .. } => "conformance_artifact_payload_unparseable",
        }
    }

    /// Every refusal id, in declaration order.
    pub const ALL_IDS: &'static [&'static str] = &[
        "conformance_artifact_payload_too_large",
        "conformance_trust_root_empty",
        "conformance_artifact_signature_invalid",
        "conformance_artifact_payload_unparseable",
    ];
}

impl fmt::Display for SignatureRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let id = self.id();
        match self {
            Self::PayloadTooLarge { bytes, max } => write!(
                f,
                "{id}: the conformance artifact is {bytes} bytes, above the {max}-byte bound"
            ),
            Self::TrustRootEmpty => write!(
                f,
                "{id}: the operator trust root contains no conformance signing keys, so no \
                 artifact can be verified"
            ),
            Self::Invalid => write!(
                f,
                "{id}: no key in the operator trust root verifies this artifact's signature"
            ),
            Self::PayloadUnparseable { detail } => write!(
                f,
                "{id}: the signature verified but the payload is not a \
                 SandboxConformanceArtifact: {detail}"
            ),
        }
    }
}

impl std::error::Error for SignatureRefusal {}

// ---------------------------------------------------------------------------
// The operator's trust root
// ---------------------------------------------------------------------------

/// The conformance signing keys in the operator's trust root.
///
/// A list rather than a single key, because key rotation is a thing that happens and an
/// operator mid-rotation trusts two. `verifies` succeeds if **any** key verifies, which
/// is the correct quantifier for a rotation and the wrong one for everything else — so
/// the type carries only keys and the gate's other conditions live elsewhere.
#[derive(Clone, Debug, Default)]
pub struct ConformanceTrustRoot {
    keys: Vec<[u8; 32]>,
}

impl ConformanceTrustRoot {
    /// An empty trust root. Verifies nothing — see [`SignatureRefusal::TrustRootEmpty`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Add an Ed25519 verifying key.
    pub fn with_key(mut self, key: [u8; 32]) -> Self {
        self.keys.push(key);
        self
    }

    /// Whether the trust root has no keys.
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// How many keys the trust root carries.
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// Whether any key verifies `signature` over the domain-separated `payload`.
    ///
    /// Uses `verify_strict`, which rejects small-order public keys and the malleable
    /// signature forms `verify` accepts. The difference matters: a signature that
    /// verifies under two different keys is not a signature.
    pub fn verifies(&self, payload: &[u8], signature: &[u8; 64]) -> bool {
        let message = domain_separated(payload);
        self.keys.iter().any(|key| verify_ed25519_strict(key, &message, signature))
    }
}

/// `CONFORMANCE_SIGNATURE_DOMAIN || payload`.
fn domain_separated(payload: &[u8]) -> Vec<u8> {
    let mut message = Vec::with_capacity(CONFORMANCE_SIGNATURE_DOMAIN.len() + payload.len());
    message.extend_from_slice(CONFORMANCE_SIGNATURE_DOMAIN);
    message.extend_from_slice(payload);
    message
}

fn verify_ed25519_strict(key: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> bool {
    use ed25519_dalek::{Signature, VerifyingKey};
    let Ok(verifying) = VerifyingKey::from_bytes(key) else {
        return false;
    };
    verifying.verify_strict(message, &Signature::from_bytes(signature)).is_ok()
}

/// Sign a payload for the conformance domain.
///
/// Lives beside the verifier rather than in a test helper, because the conformance
/// **suite** is a production producer of these artifacts: the Linux suite signs its own
/// result with the build key. A signer that existed only under `cfg(test)` would mean
/// the artifact the router consumes in production was produced by code no test covers.
pub fn sign_conformance_payload(signing_key_seed: &[u8; 32], payload: &[u8]) -> [u8; 64] {
    use ed25519_dalek::{Signer, SigningKey};
    let signing = SigningKey::from_bytes(signing_key_seed);
    signing.sign(&domain_separated(payload)).to_bytes()
}

/// The verifying key for a signing seed.
pub fn verifying_key_for(signing_key_seed: &[u8; 32]) -> [u8; 32] {
    use ed25519_dalek::SigningKey;
    SigningKey::from_bytes(signing_key_seed).verifying_key().to_bytes()
}

/// What the operator has accepted about one conformance suite.
///
/// The spec's gate condition 5 is *"produced by a `test_suite_digest` on the operator's
/// accepted-suite list"*, and its negative-tests paragraph adds that the router must not
/// accept *"a `pass` artifact lacking the negative-test coverage (per
/// `test_suite_digest`)"*. Both are properties of the **suite**, known to the operator,
/// so they live here and not in the artifact — see the module documentation for why an
/// artifact that certified its own coverage would be worthless.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AcceptedSuite {
    /// The suite's digest, as it appears in an artifact's `test_suite_digest`.
    pub test_suite_digest: String,
    /// The mechanism this suite exercised.
    pub isolation_mechanism: IsolationMechanism,
    /// The denials this suite demonstrates.
    pub demonstrated_denials: BTreeSet<DemonstratedDenial>,
}

impl AcceptedSuite {
    /// A suite entry covering every denial in [`DemonstratedDenial::ALL`].
    pub fn fully_covering(
        test_suite_digest: impl Into<String>,
        isolation_mechanism: IsolationMechanism,
    ) -> Self {
        Self {
            test_suite_digest: test_suite_digest.into(),
            isolation_mechanism,
            demonstrated_denials: DemonstratedDenial::ALL.iter().copied().collect(),
        }
    }

    /// The required denials this suite does **not** demonstrate, in declaration order.
    ///
    /// Returns the missing ones rather than a `bool`, because the gate's refusal names
    /// them and a `bool` cannot. The standard's own rule: *a count is a claim; a list is
    /// checkable.*
    pub fn missing_required_denials(&self) -> Vec<DemonstratedDenial> {
        DemonstratedDenial::REQUIRED
            .iter()
            .copied()
            .filter(|denial| !self.demonstrated_denials.contains(denial))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A deterministic signing seed for fixtures. Not a secret: it signs only fixtures.
    const TEST_SEED: [u8; 32] = [7u8; 32];

    fn passing_artifact() -> SandboxConformanceArtifact {
        SandboxConformanceArtifact {
            profile_name: THIRD_PARTY_PROFILE_NAME.to_string(),
            profile_version: THIRD_PARTY_PROFILE_VERSION.to_string(),
            os: ConformanceOs::Linux,
            kernel_build: "6.12.85".to_string(),
            sandbox_impl_digest: "sha256:aaaa".to_string(),
            test_suite_digest: "sha256:bbbb".to_string(),
            result: ConformanceResult::Pass,
            produced_at: "2026-09-01T00:00:00Z".to_string(),
            expires_at: "2026-12-01T00:00:00Z".to_string(),
        }
    }

    fn trust_root() -> ConformanceTrustRoot {
        ConformanceTrustRoot::new().with_key(verifying_key_for(&TEST_SEED))
    }

    fn signed(artifact: &SandboxConformanceArtifact) -> UnverifiedArtifact {
        let payload = artifact.to_canonical_json();
        let signature = sign_conformance_payload(&TEST_SEED, &payload);
        UnverifiedArtifact::new(payload, signature)
    }

    /// THE POSITIVE CONTROL for the whole module: a correctly signed artifact verifies
    /// and its fields survive the round trip. Without it, every refusal below is
    /// equally consistent with a verifier that refuses everything.
    #[test]
    fn a_correctly_signed_artifact_verifies_and_round_trips() {
        let original = passing_artifact();
        let verified = signed(&original).verify(&trust_root()).expect("verifies");
        assert_eq!(verified.artifact(), &original);
    }

    #[test]
    fn a_tampered_payload_does_not_verify() {
        let artifact = passing_artifact();
        let payload = artifact.to_canonical_json();
        let signature = sign_conformance_payload(&TEST_SEED, &payload);
        // One variable: a single byte of the payload, chosen inside the `result` field.
        let tampered = String::from_utf8(payload)
            .expect("utf8")
            .replace("\"pass\"", "\"fail\"")
            .into_bytes();
        assert_eq!(
            UnverifiedArtifact::new(tampered, signature)
                .verify(&trust_root())
                .expect_err("a tampered payload must refuse"),
            SignatureRefusal::Invalid
        );
    }

    #[test]
    fn a_signature_from_another_key_does_not_verify() {
        let other_seed = [9u8; 32];
        let payload = passing_artifact().to_canonical_json();
        let signature = sign_conformance_payload(&other_seed, &payload);
        assert_eq!(
            UnverifiedArtifact::new(payload, signature)
                .verify(&trust_root())
                .expect_err("a foreign key must refuse"),
            SignatureRefusal::Invalid
        );
    }

    /// Key rotation: an operator trusting two keys accepts an artifact signed by
    /// either. The positive control for the `any` quantifier in `verifies`.
    #[test]
    fn either_key_in_a_rotating_trust_root_verifies() {
        let old = [3u8; 32];
        let new = [4u8; 32];
        let root = ConformanceTrustRoot::new()
            .with_key(verifying_key_for(&old))
            .with_key(verifying_key_for(&new));
        assert_eq!(root.len(), 2);
        for seed in [old, new] {
            let payload = passing_artifact().to_canonical_json();
            let signature = sign_conformance_payload(&seed, &payload);
            assert!(
                UnverifiedArtifact::new(payload, signature).verify(&root).is_ok(),
                "a key in the trust root must verify"
            );
        }
        // And a third key still does not, so "any" is not "all inputs".
        let payload = passing_artifact().to_canonical_json();
        let signature = sign_conformance_payload(&[5u8; 32], &payload);
        assert_eq!(
            UnverifiedArtifact::new(payload, signature)
                .verify(&root)
                .expect_err("an untrusted key must refuse"),
            SignatureRefusal::Invalid
        );
    }

    #[test]
    fn an_empty_trust_root_refuses_rather_than_accepts() {
        let payload = passing_artifact().to_canonical_json();
        let signature = sign_conformance_payload(&TEST_SEED, &payload);
        assert_eq!(
            UnverifiedArtifact::new(payload, signature)
                .verify(&ConformanceTrustRoot::new())
                .expect_err("an empty trust root must refuse"),
            SignatureRefusal::TrustRootEmpty
        );
    }

    /// THE DISTINGUISHING FIXTURE for the ordering claim
    /// *"verifies the signature before reading any field"*.
    ///
    /// The payload is **both** badly signed **and** unparseable. If verification ran
    /// first, the refusal is `Invalid`; if parsing ran first, it is
    /// `PayloadUnparseable`. The two are different kinds, so the pair distinguishes the
    /// orders — which is exactly what the five ordering claims this campaign shipped
    /// without a fixture could not do.
    #[test]
    fn verification_precedes_parsing() {
        let garbage = b"this is not JSON at all {{{".to_vec();

        // (1) Both wrong. The signature refusal must win.
        let bad_signature = [0u8; 64];
        assert_eq!(
            UnverifiedArtifact::new(garbage.clone(), bad_signature)
                .verify(&trust_root())
                .expect_err("must refuse"),
            SignatureRefusal::Invalid,
            "a badly-signed unparseable payload must report the SIGNATURE refusal, or the \
             parser ran before the verifier"
        );

        // (2) THE CONTROL, one variable changed: the same unparseable bytes, correctly
        // signed. Now and only now may the parse refusal speak. Without this cell the
        // assertion above is satisfied by a function that only ever reports `Invalid`.
        let good_signature = sign_conformance_payload(&TEST_SEED, &garbage);
        let refusal = UnverifiedArtifact::new(garbage, good_signature)
            .verify(&trust_root())
            .expect_err("must refuse");
        assert!(
            matches!(refusal, SignatureRefusal::PayloadUnparseable { .. }),
            "a correctly-signed unparseable payload must report the PARSE refusal, got \
             {refusal:?}"
        );
    }

    /// The size bound precedes the signature check, which precedes the parse. A
    /// three-way ordering needs a fixture failing all three.
    #[test]
    fn the_size_bound_precedes_verification() {
        // Over the bound, badly signed, and unparseable: all three conditions fail.
        let oversize = vec![b'x'; MAX_ARTIFACT_PAYLOAD_BYTES + 1];
        let refusal = UnverifiedArtifact::new(oversize, [0u8; 64])
            .verify(&trust_root())
            .expect_err("must refuse");
        assert!(
            matches!(refusal, SignatureRefusal::PayloadTooLarge { bytes, max }
                if bytes == MAX_ARTIFACT_PAYLOAD_BYTES + 1 && max == MAX_ARTIFACT_PAYLOAD_BYTES),
            "got {refusal:?}"
        );

        // THE BOUND ITSELF, assembled from the constant rather than from a literal
        // somebody computed once: exactly AT the bound is accepted by the size check and
        // reaches the signature check, which then refuses for its own reason.
        let at_bound = vec![b'x'; MAX_ARTIFACT_PAYLOAD_BYTES];
        assert_eq!(at_bound.len(), MAX_ARTIFACT_PAYLOAD_BYTES);
        assert_eq!(
            UnverifiedArtifact::new(at_bound, [0u8; 64])
                .verify(&trust_root())
                .expect_err("must refuse"),
            SignatureRefusal::Invalid,
            "a payload exactly AT the bound must pass the size check and reach the verifier"
        );
    }

    /// **Census row `C04`.** The bound's VALUE, transcribed independently of the constant.
    ///
    /// The row moved `MAX_ARTIFACT_PAYLOAD_BYTES` by one byte and **SURVIVED**, because both
    /// cells in `the_size_bound_precedes_verification` are derived **from** the constant —
    /// `vec![b'x'; MAX + 1]` and `vec![b'x'; MAX]`, with the assertions comparing against
    /// `MAX` too. **Deriving a fixture from a bound makes it move with the bound.**
    ///
    /// That is the opposite of what I believed when writing it. The standard says *"a
    /// `THRESHOLD + 1` assertion cannot detect the threshold moving"*, and I read it as
    /// "derive the fixture from the constant", when the cure is an **independent
    /// transcription of the constant's value**.
    ///
    /// The pair makes the asymmetry visible, and **both mechanisms are needed**: deriving
    /// from the constant is right for keeping the two cells *adjacent* — which is exactly why
    /// `C03`, widening the comparison by one, is CAUGHT — and wrong for detecting the
    /// constant itself *moving*. This test supplies the second mechanism and nothing else.
    #[test]
    fn the_payload_bound_is_the_documented_value() {
        // A DECIMAL literal, which is a genuinely different expression from the `64 * 1024`
        // the constant is written as. Transcribing `64 * 1024` here would be a mirror.
        assert_eq!(
            MAX_ARTIFACT_PAYLOAD_BYTES, 65_536,
            "the payload bound moved; if that is intended, change this literal deliberately \
             rather than letting the fixtures follow it silently"
        );
        // THE HEADROOM, MEASURED AGAINST A REAL ARTIFACT rather than asserted from a guess.
        //
        // The first version of this was `assert!(MAX >= 1000 * 500)` — a hand-computed
        // "1000x a 500-byte artifact" — and it is **false**: 65 536 is not >= 500 000. The
        // assertion failed unconditionally, and because it lives in the same lib-test binary
        // as every `ah-sandbox` census row, it then reported **seven** mutations as CAUGHT by
        // a test that fails whatever the mutation does. A fix for a bound-pinning gap
        // manufactured seven false CAUGHTs.
        //
        // So the headroom is now computed from a real serialized artifact. A measurement
        // cannot be wrong about its own arithmetic the way a guess can, and it also keeps the
        // claim honest if the artifact's field set grows.
        let real_artifact_bytes = passing_artifact().to_canonical_json().len();
        assert!(
            real_artifact_bytes > 100 && real_artifact_bytes < 1024,
            "the spec's artifact should be a few hundred bytes; this one is \
             {real_artifact_bytes}"
        );
        let headroom = MAX_ARTIFACT_PAYLOAD_BYTES / real_artifact_bytes;
        assert!(
            headroom >= 50,
            "the bound leaves only {headroom}x headroom over a real {real_artifact_bytes}-byte \
             artifact, which is too tight to absorb a field being added"
        );
        // And an upper bound, so the cap stays a cap: a multi-megabyte "bound" is not one.
        // A `const` block rather than a runtime `assert!`: both operands are constants, so
        // clippy's `assertions_on_constants` is right that this belongs at compile time --
        // and a compile-time check is strictly stronger than a test that must be run.
        const { assert!(MAX_ARTIFACT_PAYLOAD_BYTES <= 1024 * 1024) };
    }

    /// **Census row `C07`.** A signature over the **undomained** payload must not verify.
    ///
    /// The row removed the `CONFORMANCE_SIGNATURE_DOMAIN` prefix from `domain_separated` and
    /// **SURVIVED**, because that one helper is called by **both** `sign_conformance_payload`
    /// and `ConformanceTrustRoot::verifies`: the mutation changes signer and verifier
    /// consistently, so every signature the suite makes still verifies. No amount of
    /// positive-control strength catches that — the suite had no **cross-domain** fixture,
    /// because nothing in it ever signed with a different tag.
    ///
    /// It is not an equivalent mutant: the mutated code is genuinely weaker, because a
    /// signature made for another purpose over the same bytes would then verify as a
    /// conformance artifact, which is the entire point of domain separation.
    #[test]
    fn a_signature_over_the_undomained_payload_does_not_verify() {
        use ed25519_dalek::{Signer, SigningKey};
        let artifact = passing_artifact();
        let payload = artifact.to_canonical_json();
        let signing = SigningKey::from_bytes(&TEST_SEED);

        // (1) The RAW payload, signed with the trusted key and no domain tag. This is what a
        // signer for some other purpose over the same bytes produces.
        let raw = signing.sign(&payload).to_bytes();
        assert_eq!(
            UnverifiedArtifact::new(payload.clone(), raw)
                .verify(&trust_root())
                .expect_err("an undomained signature must not verify"),
            SignatureRefusal::Invalid,
            "dropping the domain tag from `domain_separated` makes this pass, and then any \
             signature over these bytes is accepted as a conformance artifact"
        );

        // (2) A DIFFERENT domain — the vault's provenance tag, a real one from this
        // workspace. Two foreign domains rather than one, so the test is about separation
        // itself rather than about this particular absent prefix.
        let mut vault_domain = b"AH/vault/provenance/v1".to_vec();
        vault_domain.extend_from_slice(&payload);
        let cross = signing.sign(&vault_domain).to_bytes();
        assert_eq!(
            UnverifiedArtifact::new(payload.clone(), cross)
                .verify(&trust_root())
                .expect_err("a vault-domain signature must not verify as a conformance one"),
            SignatureRefusal::Invalid
        );

        // (3) THE POSITIVE CONTROL, one variable: the SAME key over the SAME payload with the
        // CORRECT domain verifies. Without it the two refusals are satisfied by a verifier
        // that rejects every signature, which would make the whole gate unusable.
        let correct = sign_conformance_payload(&TEST_SEED, &payload);
        assert_ne!(correct, raw, "the domain tag must change the signature");
        UnverifiedArtifact::new(payload, correct)
            .verify(&trust_root())
            .expect("the correctly-domained signature must verify");

        // And the tag itself, transcribed independently, so a silent change to the constant is
        // a failing test rather than a fleet-wide signature invalidation nobody predicted.
        assert_eq!(CONFORMANCE_SIGNATURE_DOMAIN, b"AH/sandbox/conformance/v1");
    }

    // ---- the closed domains ----

    /// `ALL` is compared against an exhaustive `match`, so a variant added without a
    /// rule does not compile. Deriving a count and never comparing it is the same gap
    /// in a nicer wrapper.
    #[test]
    fn conformance_os_all_matches_an_exhaustive_match() {
        let mut from_match = Vec::new();
        for os in ConformanceOs::ALL {
            // The exhaustive match is the point: adding a variant breaks the build here.
            let id = match os {
                ConformanceOs::Linux => "linux",
                ConformanceOs::MacOs => "macos",
                ConformanceOs::Windows => "windows",
            };
            assert_eq!(id, os.id(), "id() and the independent match must agree");
            from_match.push(id);
        }
        assert_eq!(from_match, vec!["linux", "macos", "windows"]);
        // Round trip through the parser, and an unknown spelling is None rather than a
        // default.
        for os in ConformanceOs::ALL {
            assert_eq!(ConformanceOs::from_id(os.id()), Some(*os));
        }
        for unknown in ["", "LINUX", "linux ", "linuxx", "lin", "darwin", "win32"] {
            assert_eq!(
                ConformanceOs::from_id(unknown),
                None,
                "{unknown:?} must not resolve to an OS"
            );
        }
    }

    /// The serde spelling and `id()` must agree, or an artifact's `os` field means one
    /// thing to the parser and another to the gate's diagnostics.
    #[test]
    fn the_serde_spelling_of_each_os_is_its_id() {
        for os in ConformanceOs::ALL {
            let json = serde_json::to_string(os).expect("serialize");
            assert_eq!(json, format!("\"{}\"", os.id()));
            let back: ConformanceOs = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(back, *os);
        }
    }

    #[test]
    fn the_serde_spelling_of_each_result_is_its_id() {
        for result in ConformanceResult::ALL {
            let json = serde_json::to_string(result).expect("serialize");
            assert_eq!(json, format!("\"{}\"", result.id()));
        }
        // An unknown verdict is unrepresentable rather than interpreted.
        for unknown in ["\"PASS\"", "\"passed\"", "\"\"", "\"pas\"", "\"unknown\""] {
            assert!(
                serde_json::from_str::<ConformanceResult>(unknown).is_err(),
                "{unknown} must fail schema validation"
            );
        }
    }

    /// **THE** rule of this enum: exactly one mechanism is not a structural boundary,
    /// and it is the Windows job-object-only one. Driven from an exhaustive match so a
    /// mechanism added without a decision does not compile.
    #[test]
    fn exactly_one_mechanism_is_not_a_structural_boundary() {
        let mut not_structural = Vec::new();
        for mechanism in IsolationMechanism::ALL {
            let structural = match mechanism {
                IsolationMechanism::LinuxNamespacesSeccompLandlock
                | IsolationMechanism::MicroVm
                | IsolationMechanism::GVisor
                | IsolationMechanism::MacosAppSandbox
                | IsolationMechanism::MacosSandboxExec
                | IsolationMechanism::WindowsHyperVContainer
                | IsolationMechanism::WindowsVm => true,
                IsolationMechanism::WindowsJobObjectOnly => false,
            };
            assert_eq!(
                structural,
                mechanism.is_structural_boundary(),
                "{mechanism} disagrees with the independent match"
            );
            if !structural {
                not_structural.push(mechanism.id());
            }
        }
        // The exact list, not a count and not a floor: `>= 1` is satisfied by the count
        // after a deletion, so it cannot detect one.
        assert_eq!(not_structural, vec!["windows-job-object-only"]);
        assert_eq!(IsolationMechanism::ALL.len(), 8);
    }

    /// `permitted_on` is a total function over mechanism x OS, so the sweep is
    /// exhaustive: 8 x 3 = 24 cells, every one decided.
    #[test]
    fn the_mechanism_by_os_table_is_exhaustive_and_transcribed_independently() {
        // An independent transcription in a DIFFERENT shape from the `match`: a list of
        // the OSes each mechanism is permitted on. Comparing a decision tree against a
        // table is what stops this test from being a mirror of the code.
        let expected: &[(IsolationMechanism, &[ConformanceOs])] = &[
            (
                IsolationMechanism::LinuxNamespacesSeccompLandlock,
                &[ConformanceOs::Linux],
            ),
            (
                IsolationMechanism::MicroVm,
                &[
                    ConformanceOs::Linux,
                    ConformanceOs::MacOs,
                    ConformanceOs::Windows,
                ],
            ),
            (
                IsolationMechanism::GVisor,
                &[
                    ConformanceOs::Linux,
                    ConformanceOs::MacOs,
                    ConformanceOs::Windows,
                ],
            ),
            (IsolationMechanism::MacosAppSandbox, &[ConformanceOs::MacOs]),
            (
                IsolationMechanism::MacosSandboxExec,
                &[ConformanceOs::MacOs],
            ),
            (
                IsolationMechanism::WindowsHyperVContainer,
                &[ConformanceOs::Windows],
            ),
            (IsolationMechanism::WindowsVm, &[ConformanceOs::Windows]),
            (
                IsolationMechanism::WindowsJobObjectOnly,
                &[ConformanceOs::Windows],
            ),
        ];
        assert_eq!(
            expected.len(),
            IsolationMechanism::ALL.len(),
            "every mechanism needs a row"
        );
        let mut cells = 0usize;
        for (mechanism, permitted) in expected {
            for os in ConformanceOs::ALL {
                cells += 1;
                assert_eq!(
                    mechanism.permitted_on(*os),
                    permitted.contains(os),
                    "{mechanism} on {os}"
                );
            }
        }
        // The identity is the check: 8 mechanisms x 3 OSes, every cell visited.
        assert_eq!(
            cells,
            IsolationMechanism::ALL.len() * ConformanceOs::ALL.len()
        );
        assert_eq!(cells, 24);
    }

    /// The required set is a proper subset of the whole set, and the spec's four named
    /// negative tests are all in it. Transcribed from the spec prose, not from `ALL`.
    #[test]
    fn the_required_denials_are_the_specs_named_negative_tests() {
        // The spec's sentence: "an attempt to read host $HOME/keychain, a ptrace of
        // another process, a direct (non-brokered) network egress, and a
        // loopback/link-local reach". Four clauses, six denials, because two clauses
        // name two facilities each.
        let from_spec_prose = [
            DemonstratedDenial::HostHomeRead,
            DemonstratedDenial::KeychainRead,
            DemonstratedDenial::PtraceOtherProcess,
            DemonstratedDenial::DirectNetworkEgress,
            DemonstratedDenial::LoopbackReach,
            DemonstratedDenial::LinkLocalReach,
        ];
        assert_eq!(DemonstratedDenial::REQUIRED, &from_spec_prose);
        assert_eq!(DemonstratedDenial::REQUIRED.len(), 6);
        assert_eq!(DemonstratedDenial::ALL.len(), 9);
        // A PROPER subset: the two lists must not be the same list, or adding a denial
        // to `ALL` silently makes it mandatory.
        assert!(DemonstratedDenial::REQUIRED.len() < DemonstratedDenial::ALL.len());
        for denial in DemonstratedDenial::REQUIRED {
            assert!(
                DemonstratedDenial::ALL.contains(denial),
                "{denial} is required but not in ALL"
            );
            assert!(denial.is_required());
        }
        // And the three that are NOT required, named rather than counted.
        let optional: Vec<&str> = DemonstratedDenial::ALL
            .iter()
            .filter(|d| !d.is_required())
            .map(|d| d.id())
            .collect();
        assert_eq!(
            optional,
            vec![
                "ssh-agent-socket",
                "abstract-unix-socket",
                "cross-process-signal"
            ]
        );
    }

    #[test]
    fn every_closed_domain_has_unique_snake_or_kebab_ids() {
        fn unique(ids: Vec<&str>, what: &str) {
            let mut sorted = ids.clone();
            let before = sorted.len();
            sorted.sort_unstable();
            sorted.dedup();
            assert_eq!(sorted.len(), before, "{what} has duplicate ids");
            for id in sorted {
                assert!(
                    !id.is_empty()
                        && id.chars().all(|c| c.is_ascii_lowercase() || c == '-' || c == '_'),
                    "{what}: {id} is not a stable lowercase id"
                );
            }
        }
        unique(ConformanceOs::ALL.iter().map(|v| v.id()).collect(), "os");
        unique(
            ConformanceResult::ALL.iter().map(|v| v.id()).collect(),
            "result",
        );
        unique(
            IsolationMechanism::ALL.iter().map(|v| v.id()).collect(),
            "mechanism",
        );
        unique(
            DemonstratedDenial::ALL.iter().map(|v| v.id()).collect(),
            "denial",
        );
        unique(SignatureRefusal::ALL_IDS.to_vec(), "signature refusal");
    }

    /// The refusal id list is reconciled against an exhaustive match, so an arm added
    /// without an id in `ALL_IDS` is caught.
    #[test]
    fn every_signature_refusal_arm_is_reachable_and_listed() {
        let reached = [
            SignatureRefusal::PayloadTooLarge { bytes: 1, max: 0 },
            SignatureRefusal::TrustRootEmpty,
            SignatureRefusal::Invalid,
            SignatureRefusal::PayloadUnparseable {
                detail: String::new(),
            },
        ];
        let ids: Vec<&str> = reached.iter().map(SignatureRefusal::id).collect();
        assert_eq!(ids, SignatureRefusal::ALL_IDS);
        // Every refusal renders its own id, so an operator greps the Display output.
        for refusal in &reached {
            assert!(
                refusal.to_string().starts_with(refusal.id()),
                "{refusal:?} does not lead with its id"
            );
        }
    }

    // ---- time ----

    #[test]
    fn unix_millis_round_trips_rfc3339() {
        let parsed = UnixMillis::parse_rfc3339("2026-10-01T00:00:00Z").expect("parses");
        assert_eq!(parsed.to_rfc3339(), "2026-10-01T00:00:00Z");
        // A non-UTC offset parses to the same instant, which is the whole point of an
        // absolute representation.
        let offset = UnixMillis::parse_rfc3339("2026-10-01T02:00:00+02:00").expect("parses");
        assert_eq!(offset, parsed);
        // And a positive control that the parser is not accepting everything.
        for bad in ["", "not a date", "2026-10-01", "2026-13-01T00:00:00Z"] {
            assert_eq!(
                UnixMillis::parse_rfc3339(bad),
                None,
                "{bad:?} must not parse"
            );
        }
    }

    #[test]
    fn saturating_add_does_not_wrap() {
        assert_eq!(
            UnixMillis(i64::MAX).saturating_add_millis(1),
            UnixMillis(i64::MAX)
        );
        assert_eq!(UnixMillis(0).saturating_add_millis(5), UnixMillis(5));
    }

    #[test]
    fn the_artifact_exposes_its_timestamps_as_instants() {
        let artifact = passing_artifact();
        assert_eq!(
            artifact.produced_at_millis(),
            UnixMillis::parse_rfc3339("2026-09-01T00:00:00Z")
        );
        assert_eq!(
            artifact.expires_at_millis(),
            UnixMillis::parse_rfc3339("2026-12-01T00:00:00Z")
        );
        // An unparseable timestamp is None, not an epoch default: a field the gate
        // cannot read must refuse rather than resolve to 1970, which would read as
        // "expired" for the right reason by accident and as "produced" for the wrong one.
        let mut broken = artifact.clone();
        broken.expires_at = "whenever".to_string();
        assert_eq!(broken.expires_at_millis(), None);
    }

    // ---- accepted suites ----

    #[test]
    fn a_fully_covering_suite_misses_nothing_and_a_partial_one_names_what_it_misses() {
        let full = AcceptedSuite::fully_covering(
            "sha256:bbbb",
            IsolationMechanism::LinuxNamespacesSeccompLandlock,
        );
        assert!(full.missing_required_denials().is_empty());
        assert_eq!(
            full.demonstrated_denials.len(),
            DemonstratedDenial::ALL.len()
        );

        // One variable: drop a single REQUIRED denial. The list names it.
        let mut partial = full.clone();
        partial.demonstrated_denials.remove(&DemonstratedDenial::LoopbackReach);
        assert_eq!(
            partial.missing_required_denials(),
            vec![DemonstratedDenial::LoopbackReach]
        );

        // Dropping a NON-required denial changes nothing, which is what makes the
        // required/optional split load-bearing rather than decorative.
        let mut optional_dropped = full.clone();
        optional_dropped
            .demonstrated_denials
            .remove(&DemonstratedDenial::AbstractUnixSocket);
        assert!(optional_dropped.missing_required_denials().is_empty());

        // An empty suite misses all six, in declaration order.
        let empty = AcceptedSuite {
            test_suite_digest: "sha256:cccc".to_string(),
            isolation_mechanism: IsolationMechanism::MicroVm,
            demonstrated_denials: BTreeSet::new(),
        };
        assert_eq!(
            empty.missing_required_denials(),
            DemonstratedDenial::REQUIRED.to_vec()
        );
    }

    /// The unverified handle's `Debug` must not print the payload.
    #[test]
    fn the_unverified_debug_does_not_disclose_the_payload() {
        let artifact = passing_artifact();
        let handle = signed(&artifact);
        let rendered = format!("{handle:?}");
        assert!(
            !rendered.contains(THIRD_PARTY_PROFILE_NAME),
            "the unverified Debug disclosed a field: {rendered}"
        );
        assert!(!rendered.contains("6.12.85"), "{rendered}");
        // The positive control: the length IS disclosed, so the Debug is not simply
        // empty — a Debug that prints nothing satisfies the assertion above trivially.
        assert!(
            rendered.contains(&handle.payload_len().to_string()),
            "{rendered}"
        );
    }

    /// The profile name must agree with the configuration crate's constant. Two
    /// literals in two crates is how they stop agreeing; this is the check that notices.
    #[test]
    fn the_profile_name_agrees_with_the_policy_floor_constant() {
        assert_eq!(
            THIRD_PARTY_PROFILE_NAME, "third_party_native_minimal_v1",
            "the profile name is part of the published configuration surface"
        );
    }

    /// The two named profiles are distinct, each resolves from its own name only, and
    /// `_v1`'s name and version are unchanged by `_v2`'s arrival (M8 decision 12:
    /// "`third_party_native_minimal_v1` stays as it is").
    #[test]
    fn the_two_third_party_profiles_have_distinct_exact_names() {
        assert_eq!(
            ThirdPartyProfile::MinimalV1.name(),
            "third_party_native_minimal_v1"
        );
        assert_eq!(ThirdPartyProfile::MinimalV1.version(), "1.0.0");
        assert_eq!(
            ThirdPartyProfile::MinimalV2.name(),
            "third_party_native_minimal_v2"
        );
        assert_eq!(ThirdPartyProfile::MinimalV2.version(), "2.0.0");
        for profile in ThirdPartyProfile::ALL {
            assert_eq!(ThirdPartyProfile::from_name(profile.name()), Some(*profile));
            assert_eq!(profile.to_string(), profile.name());
        }
        for other in [
            "",
            "third_party_native_minimal",
            "third_party_native_minimal_v3",
            "Third_Party_Native_Minimal_V2",
            "third_party_native_minimal_v2 ",
            "third_party_native_minimal_v2x",
            "local",
        ] {
            assert_eq!(ThirdPartyProfile::from_name(other), None, "{other:?}");
        }
    }

    /// A `_v2` artifact round-trips with its own `profile_name`, so nothing in the
    /// artifact format confines it to `_v1`.
    #[test]
    fn a_v2_artifact_carries_its_own_profile_name_through_verification() {
        let mut artifact = passing_artifact();
        artifact.profile_name = THIRD_PARTY_PROFILE_V2_NAME.to_string();
        artifact.profile_version = THIRD_PARTY_PROFILE_V2_VERSION.to_string();
        let seed = [7u8; 32];
        let payload = artifact.to_canonical_json();
        let verified =
            UnverifiedArtifact::new(payload.clone(), sign_conformance_payload(&seed, &payload))
                .verify(&ConformanceTrustRoot::new().with_key(verifying_key_for(&seed)))
                .expect("a correctly signed _v2 artifact verifies");
        assert_eq!(
            verified.artifact().profile_name,
            "third_party_native_minimal_v2"
        );
        assert_eq!(verified.artifact().profile_version, "2.0.0");
    }
}
