// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session **trust class**, and the two witnesses that make the
//! response-path un-shield structurally unavailable to a third-party session.
//!
//! TPWI M16 deliverable 2. The normative text is
//! `specs/Outbound-Secret-Shielding.md` → "Session trust class and
//! untrusted-session behavior" (the trust-class table, and
//! "Rehydration-to-agent is structurally impossible"), and
//! `platform/specs/Third-Party-Web-Integration.md` → "MCP tool authorization,
//! data-flow labels, and egress".
//!
//! # Why a witness and not a boolean
//!
//! The spec's requirement is *"there is no code path and no config that can
//! enable it"* — not "the code checks a flag first". A boolean parameter is
//! satisfied by any caller that passes `true`, and the compiler cannot tell a
//! considered `true` from a forgotten one.
//!
//! So the capability is carried by a **value** instead:
//! [`TrustedLocalWitness`] has a private field, no public constructor, no
//! `Default`, and is neither `Clone` nor `Copy`. The only way to obtain a
//! reference to one is to `match` a [`SessionTrustClass`] and land in the
//! [`SessionTrustClass::TrustedLocal`] arm — and the only producer of a
//! `SessionTrustClass` is [`SessionTrustClass::for_session`], which decides the
//! class from the presence of a third-party grant.
//!
//! A `third_party_no_store` session therefore holds no value of the type the
//! un-shield constructor demands. The un-shield is not *refused* for it; it is
//! **unrepresentable**.
//!
//! # What this module does NOT claim
//!
//! It does not make the class non-overridable. Which scope may set it, and the
//! refusal when a lower-trust scope tries to relax it, are TPWI **M17**'s
//! policy-floor deliverables. This module supplies the type M17 constrains.

use std::fmt;

/// The environment marker an executor sets when it launches a session under a
/// third-party BYOS grant.
///
/// One spelling, in one place: `ah-cli` reads it from two unrelated call sites
/// (the `branch` hook trust tiering and the proxy launch flags), and two
/// hand-written string literals is how those two sites end up disagreeing about
/// which sessions are third-party.
pub const THIRD_PARTY_GRANT_ENV: &str = "AH_THIRD_PARTY_GRANT";

/// Whether a third-party BYOS grant is in force for this session.
///
/// An enum rather than a `bool` because it is the *sole* input to the
/// trust-class decision: a `bool` argument at a call site reads as noise, and a
/// mis-wired `false` is invisible in review.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThirdPartyGrantPresence {
    /// No third-party grant: a fully trusted local session.
    Absent,
    /// A third-party grant is in force.
    Present,
}

/// Proof that the bearer's session is a **fully trusted local** session.
///
/// Construction is private to this module and happens only inside
/// [`SessionTrustClass::for_session`]. Deliberately not `Clone`, not `Copy`, and
/// with no `Default`: every one of those would be a second way to bring a
/// witness into existence.
#[derive(Debug)]
pub struct TrustedLocalWitness {
    /// Private, unit-valued: blocks struct-literal construction from any other
    /// module or crate.
    _sealed: (),
}

/// Proof that the bearer's session runs under a third-party grant, i.e. the
/// `third_party_no_store` trust class.
///
/// Carried so that code which must behave differently for a third-party session
/// can be handed evidence rather than a flag, and so the `match` in
/// [`SessionTrustClass`] is total over two *named* cases rather than over a
/// boolean.
#[derive(Debug)]
pub struct ThirdPartyNoStoreWitness {
    _sealed: (),
}

/// The trust class of one session, fixed at launch.
///
/// Exhaustive on purpose (no `#[non_exhaustive]`): every consumer must decide
/// what it does for both classes, and adding a third class must break every
/// consumer rather than silently take one of the existing paths.
#[derive(Debug)]
pub enum SessionTrustClass {
    /// The agent and its outputs are trusted; the response-path un-shield is
    /// available.
    TrustedLocal(TrustedLocalWitness),
    /// The session is reachable by a third party; the agent never holds a
    /// plaintext secret and the response-path un-shield does not exist for it.
    ThirdPartyNoStore(ThirdPartyNoStoreWitness),
}

impl SessionTrustClass {
    /// The stable identifier of the trusted-local class.
    pub const TRUSTED_LOCAL_ID: &'static str = "trusted-local";
    /// The stable identifier of the third-party class.
    ///
    /// The class is the one `specs/Outbound-Secret-Shielding.md`'s trust-class
    /// table names, but this is **not** that document's spelling: the spec writes
    /// `third_party_no_store` with underscores, and these ids are CLI-flag values
    /// (`--session-trust-class`), so they are kebab-case to match every other flag
    /// value in the binary — including the sibling `trusted-local`, which the
    /// spec's table writes as prose ("Trusted local"). Stated here rather than
    /// claimed verbatim, because a citation that does not survive being opened is
    /// worse than none.
    pub const THIRD_PARTY_NO_STORE_ID: &'static str = "third-party-no-store";

    /// Every class identifier, in canonical order.
    ///
    /// Compared against [`Self::ordinal`] by a test, so a class that gains a
    /// variant without gaining a row here fails the suite rather than becoming
    /// unparseable in one direction only.
    pub const ALL_IDS: &'static [&'static str] =
        &[Self::TRUSTED_LOCAL_ID, Self::THIRD_PARTY_NO_STORE_ID];

    /// Decide the trust class for a session.
    ///
    /// **The only producer of either witness.**
    pub fn for_session(grant: ThirdPartyGrantPresence) -> Self {
        match grant {
            ThirdPartyGrantPresence::Absent => {
                Self::TrustedLocal(TrustedLocalWitness { _sealed: () })
            }
            ThirdPartyGrantPresence::Present => {
                Self::ThirdPartyNoStore(ThirdPartyNoStoreWitness { _sealed: () })
            }
        }
    }

    /// Decide the trust class from the executor-propagated environment marker.
    ///
    /// Fail-safe direction: anything other than an explicitly falsy/absent
    /// marker is read as `Present`, so a marker whose spelling drifts errs
    /// toward the *stricter* class.
    pub fn from_env() -> Self {
        Self::for_session(third_party_grant_presence_from_env())
    }

    /// The stable identifier for this class.
    ///
    /// Exhaustive `match` with no wildcard arm: a third class fails to compile
    /// here rather than borrowing another class's identifier.
    pub const fn id(&self) -> &'static str {
        match self {
            Self::TrustedLocal(_) => Self::TRUSTED_LOCAL_ID,
            Self::ThirdPartyNoStore(_) => Self::THIRD_PARTY_NO_STORE_ID,
        }
    }

    /// The class's position in [`Self::ALL_IDS`].
    ///
    /// Exists so a test can assert the list and the enum agree, rather than
    /// trusting a hand-maintained literal.
    pub const fn ordinal(&self) -> usize {
        match self {
            Self::TrustedLocal(_) => 0,
            Self::ThirdPartyNoStore(_) => 1,
        }
    }

    /// Parse a class identifier into a class.
    ///
    /// Note this constructs a witness, so it is as load-bearing as
    /// [`Self::for_session`]: an unrecognized identifier is an **error**, never
    /// a default, because defaulting an unknown spelling to `trusted-local`
    /// would hand a third-party session the un-shield.
    pub fn from_id(id: &str) -> Result<Self, UnknownTrustClass> {
        if id == Self::TRUSTED_LOCAL_ID {
            Ok(Self::for_session(ThirdPartyGrantPresence::Absent))
        } else if id == Self::THIRD_PARTY_NO_STORE_ID {
            Ok(Self::for_session(ThirdPartyGrantPresence::Present))
        } else {
            Err(UnknownTrustClass { id: id.to_string() })
        }
    }

    /// The trusted-local witness, when this session is trusted-local.
    ///
    /// The only accessor. A `third_party_no_store` class returns `None` and
    /// there is no other route to a `&TrustedLocalWitness`.
    pub const fn trusted_local(&self) -> Option<&TrustedLocalWitness> {
        match self {
            Self::TrustedLocal(w) => Some(w),
            Self::ThirdPartyNoStore(_) => None,
        }
    }

    /// The third-party witness, when this session runs under a grant.
    pub const fn third_party_no_store(&self) -> Option<&ThirdPartyNoStoreWitness> {
        match self {
            Self::TrustedLocal(_) => None,
            Self::ThirdPartyNoStore(w) => Some(w),
        }
    }

    /// True when the agent in this session must never hold a plaintext secret.
    pub const fn agent_never_holds_plaintext(&self) -> bool {
        match self {
            Self::TrustedLocal(_) => false,
            Self::ThirdPartyNoStore(_) => true,
        }
    }
}

impl fmt::Display for SessionTrustClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// An identifier that names no trust class.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnknownTrustClass {
    /// The unrecognized identifier, echoed for diagnostics.
    pub id: String,
}

impl fmt::Display for UnknownTrustClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unknown session trust class {:?}; expected one of {:?}",
            self.id,
            SessionTrustClass::ALL_IDS
        )
    }
}

impl std::error::Error for UnknownTrustClass {}

/// Why a requested trust class was refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TrustClassRefusal {
    /// The requested identifier names no class.
    Unknown(UnknownTrustClass),
    /// A launcher asked for `trusted-local` for a session the executor marked as
    /// running under a third-party grant.
    ///
    /// **Refused, not downgraded.** The requested value is the *weaker* one, and
    /// silently upgrading it would leave a launcher believing it got the
    /// reversible un-shield while the session did not — which is the worse of the
    /// two confusions, because it hides a misconfiguration that the next
    /// milestone's policy floor needs to see.
    RelaxationUnderGrant {
        /// What was asked for.
        requested: &'static str,
        /// The marker that forbids it.
        marker_env: &'static str,
    },
    /// A configuration scope asked for a weaker class than a **trusted scope**
    /// already required, with no grant marker in force.
    ///
    /// TPWI M17 (M16 residual 3): the scope dimension of the floor. Separate from
    /// [`Self::RelaxationUnderGrant`] because the two name different floors, and a
    /// diagnostic that blamed `AH_THIRD_PARTY_GRANT` for a user-config floor would
    /// send an operator looking for a variable that is not set.
    RelaxationBelowScopeFloor {
        /// What was asked for.
        requested: &'static str,
        /// The trust tier of the scope that asked.
        requesting_tier: &'static str,
        /// The class a trusted scope already required.
        floor: &'static str,
    },
}

impl fmt::Display for TrustClassRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(e) => e.fmt(f),
            Self::RelaxationUnderGrant {
                requested,
                marker_env,
            } => write!(
                f,
                "refusing to run this session as {requested:?}: {marker_env} marks it as running \
                 under a third-party grant, and a third-party session must be \
                 {third_party}. A lower-trust request may make the class stricter, never weaker.",
                third_party = SessionTrustClass::THIRD_PARTY_NO_STORE_ID
            ),
            Self::RelaxationBelowScopeFloor {
                requested,
                requesting_tier,
                floor,
            } => write!(
                f,
                "refusing to run this session as {requested:?}: a trusted configuration scope \
                 already requires {floor:?}, and a {requesting_tier} scope may make the session \
                 trust class stricter, never weaker."
            ),
        }
    }
}

impl std::error::Error for TrustClassRefusal {}

/// Resolve the effective trust class from what a launcher **requested** and what
/// the executor **marked**.
///
/// # This is a monotone floor, and that is the whole point
///
/// A trust class carried only by a CLI flag is an argument-provenance surface:
/// the enforcement is a convention if any caller can pass the trusted class for a
/// third-party session. So the marker the *executor* sets is a floor the request
/// cannot go under:
///
/// | requested | marker `Absent` | marker `Present` |
/// |---|---|---|
/// | *(none)* | `trusted-local` | **`third-party-no-store`** |
/// | `trusted-local` | `trusted-local` | **refused** |
/// | `third-party-no-store` | `third-party-no-store` | `third-party-no-store` |
/// | anything else | refused | refused |
///
/// Three properties worth naming, because each closes a way the flag could have
/// been decorative:
///
/// - **Omitting the flag under a grant does not get the trusted class.** The
///   default is `trusted-local` only when the marker is absent too, so a launcher
///   that simply forgot to pass the flag still gets the strict class.
/// - **Asking for the trusted class under a grant is a refusal**, not a silent
///   upgrade — a misconfiguration that fails loudly is the one M17's policy floor
///   can act on.
/// - **Asking for the strict class with no marker is honoured.** Stricter than
///   the floor is always allowed; that is what makes it a floor rather than an
///   assignment.
///
/// The marker is a **parameter** rather than read from the environment inside, so
/// the decision is testable over its whole (closed, 4 × 2) domain without
/// mutating process environment — which is a global shared by every test in the
/// binary. Callers pass [`third_party_grant_presence_from_env`].
///
/// # What this does NOT do
///
/// It does not consult repo/user/org configuration, and it does not know about
/// the other security-critical keys. Classifying those and applying an enforced
/// system/org/grant policy **last** as a non-overridable constraint is TPWI
/// **M17**'s deliverable; this function is the piece of it that M16 needs and can
/// carry on its own.
pub fn resolve_session_trust_class(
    requested: Option<&str>,
    marker: ThirdPartyGrantPresence,
) -> Result<SessionTrustClass, TrustClassRefusal> {
    let requested = match requested {
        None => None,
        Some(id) => Some(SessionTrustClass::from_id(id).map_err(TrustClassRefusal::Unknown)?),
    };
    match (requested, marker) {
        // No request: the marker decides, so a forgotten flag still gets the
        // strict class under a grant.
        (None, presence) => Ok(SessionTrustClass::for_session(presence)),
        // A request for the strict class is always honoured: stricter than the
        // floor is allowed whatever the marker says.
        (Some(SessionTrustClass::ThirdPartyNoStore(w)), _) => {
            Ok(SessionTrustClass::ThirdPartyNoStore(w))
        }
        // A request for the trusted class is honoured only with no grant.
        (Some(SessionTrustClass::TrustedLocal(w)), ThirdPartyGrantPresence::Absent) => {
            Ok(SessionTrustClass::TrustedLocal(w))
        }
        (Some(SessionTrustClass::TrustedLocal(_)), ThirdPartyGrantPresence::Present) => {
            Err(TrustClassRefusal::RelaxationUnderGrant {
                requested: SessionTrustClass::TRUSTED_LOCAL_ID,
                marker_env: THIRD_PARTY_GRANT_ENV,
            })
        }
    }
}

/// A request for a session trust class, together with the **trust tier of the
/// scope that made it**.
///
/// TPWI M17 (M16 residual 3). M16's floor had two dimensions — the requested class
/// and the executor's grant marker — and could not express the third: *which
/// configuration scope asked*. A repo `.agents/config.toml` and a `--config` file
/// and a flag all arrived at [`resolve_session_trust_class`] as the same
/// `Option<&str>`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TrustClassRequest<'a> {
    /// The requested class identifier, as written.
    pub requested: &'a str,
    /// The trust tier of the scope that wrote it.
    pub tier: crate::policy_floor::ConfigScopeTier,
}

impl<'a> TrustClassRequest<'a> {
    /// A request from a scope in the given tier.
    pub const fn new(requested: &'a str, tier: crate::policy_floor::ConfigScopeTier) -> Self {
        Self { requested, tier }
    }
}

/// Resolve the effective trust class from a **scoped** request, the executor's
/// grant marker, and the strictest class any *trusted* scope asked for.
///
/// # The scope dimension (TPWI M17, M16 residual 3)
///
/// [`resolve_session_trust_class`] is this function with `scope_floor = None` and
/// the request's tier ignored, and it stays the shape every existing caller uses.
/// What the scope dimension adds is one rule, in the same monotone direction as
/// the marker:
///
/// > A scope may make the class **stricter** but never **weaker** — where "the
/// > floor" is now the *maximum* of the executor's marker and the strictest class
/// > any trusted scope requested.
///
/// So, over the closed domain (requested class × marker × requesting tier ×
/// trusted-scope floor):
///
/// | requested | marker | trusted-scope floor | result |
/// |---|---|---|---|
/// | `trusted-local` | `Absent` | none | `trusted-local` — **honoured from any tier, including repo** |
/// | `trusted-local` | `Absent` | `third-party-no-store` | **refused** — a scope may not weaken a trusted scope's stricter class |
/// | `trusted-local` | `Present` | any | **refused** — the enforced floor is applied last |
/// | `third-party-no-store` | any | any | honoured — stricter is always allowed |
/// | *(none)* | `Absent` | none | `trusted-local` |
/// | *(none)* | `Absent` | `third-party-no-store` | `third-party-no-store` |
/// | *(none)* | `Present` | any | `third-party-no-store` |
/// | unrecognized | any | any | refused |
///
/// **The first row is the load-bearing one, and it is a positive control rather
/// than a permission.** A repo-scope `trusted-local` request with no grant and no
/// stricter trusted scope *is* honoured, which is what makes the refusal in rows 2
/// and 3 demonstrably about the floor rather than about repo scope being ignored
/// wholesale. A rule that refused every repo-scope request would satisfy every
/// negative assertion in this table and be wrong.
///
/// `scope_floor` is the strictest class any trusted scope requested, `None` when
/// none did. It is a **parameter** for the same reason the marker is: the decision
/// stays testable over its whole domain without reaching for global state.
pub fn resolve_session_trust_class_with_scope(
    request: Option<TrustClassRequest<'_>>,
    marker: ThirdPartyGrantPresence,
    scope_floor: Option<&str>,
) -> Result<SessionTrustClass, TrustClassRefusal> {
    // A trusted scope's stricter class raises the floor exactly as the marker
    // does. Parsed rather than string-compared so an unrecognized floor spelling
    // cannot silently lower it.
    let floor_is_strict = match scope_floor {
        None => false,
        Some(id) => matches!(
            SessionTrustClass::from_id(id).map_err(TrustClassRefusal::Unknown)?,
            SessionTrustClass::ThirdPartyNoStore(_)
        ),
    };
    let effective_marker = match (marker, floor_is_strict) {
        (ThirdPartyGrantPresence::Present, _) | (_, true) => ThirdPartyGrantPresence::Present,
        (ThirdPartyGrantPresence::Absent, false) => ThirdPartyGrantPresence::Absent,
    };

    let resolved =
        resolve_session_trust_class(request.map(|request| request.requested), effective_marker);
    match resolved {
        // Re-attribute the refusal so the diagnostic names the *actual* floor: a
        // trusted scope's stricter class is not the `AH_THIRD_PARTY_GRANT` marker,
        // and reporting it as one would send an operator looking for an
        // environment variable that is not set.
        Err(TrustClassRefusal::RelaxationUnderGrant { requested, .. })
            if marker == ThirdPartyGrantPresence::Absent =>
        {
            Err(TrustClassRefusal::RelaxationBelowScopeFloor {
                requested,
                requesting_tier: request.map(|request| request.tier.id()).unwrap_or("unknown"),
                floor: SessionTrustClass::THIRD_PARTY_NO_STORE_ID,
            })
        }
        other => other,
    }
}

/// Read [`THIRD_PARTY_GRANT_ENV`] and classify it.
///
/// `unset`, empty, `0`, `false`, `no` and `off` (case-insensitively, after
/// trimming) mean [`ThirdPartyGrantPresence::Absent`]; **everything else** means
/// `Present`, including a value that is not valid Unicode. The asymmetry is
/// deliberate: an unrecognized value must not be read as "no grant".
///
/// The variable is read with [`std::env::var_os`]: a reader that treats every
/// [`std::env::var`] error as "unset" reads [`std::env::VarError::NotUnicode`]
/// as no grant, so any non-Unicode byte sequence would switch the grant off.
pub fn third_party_grant_presence_from_env() -> ThirdPartyGrantPresence {
    third_party_grant_presence_from_os(std::env::var_os(THIRD_PARTY_GRANT_ENV).as_deref())
}

/// Classify the marker as the environment holds it: `None` when unset. A value
/// that is not valid Unicode cannot be one of the recognized "no grant"
/// spellings, so it is a grant in force (fail closed). Split out from
/// [`third_party_grant_presence_from_env`] so the decision is testable without
/// mutating process environment.
pub fn third_party_grant_presence_from_os(
    raw: Option<&std::ffi::OsStr>,
) -> ThirdPartyGrantPresence {
    match raw {
        None => ThirdPartyGrantPresence::Absent,
        Some(value) => match value.to_str() {
            Some(text) => third_party_grant_presence_from_marker(text),
            None => ThirdPartyGrantPresence::Present,
        },
    }
}

/// Classify an already-read marker value. Split out from
/// [`third_party_grant_presence_from_env`] so the decision is testable without
/// mutating process environment, which is a global shared by every test in the
/// binary.
pub fn third_party_grant_presence_from_marker(raw: &str) -> ThirdPartyGrantPresence {
    let normalized = raw.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "" | "0" | "false" | "no" | "off" => ThirdPartyGrantPresence::Absent,
        _ => ThirdPartyGrantPresence::Present,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The identifier list and the enum must agree in both directions. An
    /// `ALL_IDS` that lost a row, or an enum that gained a variant without one,
    /// fails here rather than becoming parseable in one direction only.
    #[test]
    fn t_trust_class_ids_and_ordinals_agree() {
        // Independently transcribed, not derived from `ALL_IDS`: the spec's
        // trust-class table has exactly two rows.
        let expected = ["trusted-local", "third-party-no-store"];
        assert_eq!(SessionTrustClass::ALL_IDS, &expected[..]);

        for (index, id) in SessionTrustClass::ALL_IDS.iter().enumerate() {
            let class = SessionTrustClass::from_id(id).expect("canonical id parses");
            assert_eq!(class.id(), *id);
            assert_eq!(
                class.ordinal(),
                index,
                "ordinal disagrees with ALL_IDS for {id}"
            );
        }
    }

    /// The witness accessors are exclusive: exactly one of the two answers
    /// `Some` for any class. Without this, a class could yield *both* and the
    /// un-shield gate would be satisfiable from either arm.
    #[test]
    fn t_exactly_one_witness_per_class() {
        let trusted = SessionTrustClass::for_session(ThirdPartyGrantPresence::Absent);
        assert!(trusted.trusted_local().is_some());
        assert!(trusted.third_party_no_store().is_none());
        assert!(!trusted.agent_never_holds_plaintext());

        let third_party = SessionTrustClass::for_session(ThirdPartyGrantPresence::Present);
        // The load-bearing assertion of this whole module: a third-party
        // session has no `&TrustedLocalWitness` to hand the un-shield
        // constructor.
        assert!(third_party.trusted_local().is_none());
        assert!(third_party.third_party_no_store().is_some());
        assert!(third_party.agent_never_holds_plaintext());
    }

    /// The four shapes for an identity comparison, plus the positive control.
    /// `from_id` compares class identifiers, and an unrelated negative
    /// (`"nonsense"`) cannot distinguish `==` from `starts_with`.
    #[test]
    fn t_trust_class_id_comparison_is_exact() {
        // Positive control: the exact identifiers parse, and to the right class.
        assert!(
            SessionTrustClass::from_id("trusted-local")
                .expect("exact id")
                .trusted_local()
                .is_some()
        );
        assert!(
            SessionTrustClass::from_id("third-party-no-store")
                .expect("exact id")
                .third_party_no_store()
                .is_some()
        );

        // 1. extension — a suffix on the expected value, with and without a
        //    separator boundary. `starts_with` would accept both.
        for extended in [
            "trusted-local-but-not",
            "trusted-localx",
            "third-party-no-store-x",
        ] {
            assert_eq!(
                SessionTrustClass::from_id(extended).unwrap_err().id,
                extended,
                "an extension of a class id must not parse"
            );
        }
        // 2. prefix — a proper prefix. `ends_with`/`contains` would accept it.
        for prefix in [
            "trusted",
            "trusted-loca",
            "third-party",
            "third-party-no-stor",
        ] {
            assert!(
                SessionTrustClass::from_id(prefix).is_err(),
                "prefix {prefix} must not parse"
            );
        }
        // 3. empty.
        assert!(SessionTrustClass::from_id("").is_err());
        // 4. case variant — these ids are compared as raw ASCII with no
        //    normalization step, so a case variant MUST be refused. If a
        //    normalizer is ever added upstream this assertion is the thing that
        //    forces the decision to be made deliberately.
        for cased in ["Trusted-Local", "TRUSTED-LOCAL", "Third-Party-No-Store"] {
            assert!(
                SessionTrustClass::from_id(cased).is_err(),
                "case variant {cased} must not parse"
            );
        }
        // An unrelated value, for completeness — this is the *weak* negative
        // that the four above exist because it cannot detect a degrade.
        assert!(SessionTrustClass::from_id("nonsense").is_err());
    }

    /// The marker classifier errs toward the stricter class. A value nobody
    /// anticipated must not be read as "no grant".
    #[test]
    fn t_grant_marker_defaults_to_present_on_anything_unrecognized() {
        for absent in ["", "  ", "0", "false", "FALSE", " no ", "off", "Off"] {
            assert_eq!(
                third_party_grant_presence_from_marker(absent),
                ThirdPartyGrantPresence::Absent,
                "{absent:?} should read as no grant"
            );
        }
        for present in [
            "1", "true", "TRUE", "yes", "on", "maybe", "2", "grant-7", "-",
        ] {
            assert_eq!(
                third_party_grant_presence_from_marker(present),
                ThirdPartyGrantPresence::Present,
                "{present:?} should read as a grant in force"
            );
        }
    }

    /// **The whole resolution domain, swept.**
    ///
    /// `resolve_session_trust_class`'s input domain is closed — four request
    /// spellings that matter × two marker states — so it gets an exhaustive
    /// sweep against an independently written expectation table rather than
    /// hand-picked examples. The table below is transcribed from the doc comment's
    /// grid, which is transcribed from the requirement; the implementation is a
    /// `match` on a tuple, so the two are different shapes.
    #[test]
    fn t_the_env_floor_cannot_be_relaxed_by_a_flag() {
        /// `Ok(id)` or `Err(discriminant)`.
        #[derive(Debug, Eq, PartialEq)]
        enum Expect {
            Class(&'static str),
            RelaxationUnderGrant,
            Unknown,
        }
        use Expect::*;
        use ThirdPartyGrantPresence::{Absent, Present};

        let table: &[(Option<&str>, ThirdPartyGrantPresence, Expect)] = &[
            (None, Absent, Class("trusted-local")),
            // The load-bearing row: a launcher that forgot the flag STILL gets
            // the strict class under a grant.
            (None, Present, Class("third-party-no-store")),
            (Some("trusted-local"), Absent, Class("trusted-local")),
            // The other load-bearing row: asking for the weaker class under a
            // grant is refused, not silently upgraded.
            (Some("trusted-local"), Present, RelaxationUnderGrant),
            // Stricter than the floor is always allowed.
            (
                Some("third-party-no-store"),
                Absent,
                Class("third-party-no-store"),
            ),
            (
                Some("third-party-no-store"),
                Present,
                Class("third-party-no-store"),
            ),
            // Unrecognized spellings are refused in BOTH marker states, so an
            // absent marker cannot turn a typo into the trusted class.
            (Some("trusted_local"), Absent, Unknown),
            (Some("trusted_local"), Present, Unknown),
            (Some(""), Absent, Unknown),
            (Some(""), Present, Unknown),
            (Some("Trusted-Local"), Absent, Unknown),
            (Some("trusted-local-x"), Absent, Unknown),
            (Some("trusted"), Absent, Unknown),
        ];

        for (requested, marker, expect) in table {
            let got = resolve_session_trust_class(*requested, *marker);
            let actual = match &got {
                Ok(class) => Class(match class.id() {
                    "trusted-local" => "trusted-local",
                    "third-party-no-store" => "third-party-no-store",
                    other => panic!("unexpected class id {other}"),
                }),
                Err(TrustClassRefusal::RelaxationUnderGrant { .. }) => RelaxationUnderGrant,
                Err(TrustClassRefusal::Unknown(_)) => Unknown,
                // M17 added the scope dimension. This arm exists so the sweep is
                // exhaustive over the refusal enum: the marker-only entry point
                // cannot produce it, and a build in which it can is a defect
                // this assertion reports rather than a case the table absorbs.
                Err(TrustClassRefusal::RelaxationBelowScopeFloor { .. }) => panic!(
                    "resolve_session_trust_class has no scope input and must not \
                     produce a scope-floor refusal"
                ),
            };
            assert_eq!(&actual, expect, "requested={requested:?} marker={marker:?}");
        }

        // The sweep covers both marker states for every distinct request
        // spelling it lists, which is the property that makes it a sweep rather
        // than a sample. Two spellings are deliberately probed under one marker
        // only (a case variant and an extension), so the count is 13 rather than
        // an even 2 × n.
        assert_eq!(table.len(), 13);

        // The refusal must say enough to diagnose: the requested value, the
        // marker that forbade it, and which class is required.
        let refusal = resolve_session_trust_class(Some("trusted-local"), Present)
            .expect_err("a relaxation under a grant must be refused");
        let rendered = refusal.to_string();
        assert!(rendered.contains("trusted-local"), "{rendered}");
        assert!(rendered.contains("AH_THIRD_PARTY_GRANT"), "{rendered}");
        assert!(rendered.contains("third-party-no-store"), "{rendered}");
        assert_eq!(
            refusal,
            TrustClassRefusal::RelaxationUnderGrant {
                requested: "trusted-local",
                marker_env: "AH_THIRD_PARTY_GRANT",
            }
        );
    }

    /// **The env-reading step itself is asserted**, at one fixed call site, in
    /// both directions.
    ///
    /// Census row ST12 replaced `third_party_grant_presence_from_env`'s
    /// `Ok(raw) => third_party_grant_presence_from_marker(&raw)` arm with a
    /// hard-coded `Absent` — so a marker that IS set read as no grant — and the
    /// suite stayed green. Every test in this module classified an
    /// already-read string; **nothing read the environment**, which is the one
    /// step a caller cannot substitute for. The marker classifier being
    /// exhaustively swept is not the same claim as the env reader consulting it.
    ///
    /// No `serial_test` dependency: `cargo nextest` runs each test in its own
    /// **process**, so this mutation is process-local. Under a thread-based runner
    /// it would need serializing, which is why the guard restores unconditionally
    /// on drop rather than at the end of the body.
    #[test]
    fn t_the_env_reader_actually_reads_the_environment() {
        struct Guard(Option<std::ffi::OsString>);
        impl Drop for Guard {
            fn drop(&mut self) {
                match &self.0 {
                    Some(v) => unsafe { std::env::set_var(THIRD_PARTY_GRANT_ENV, v) },
                    None => unsafe { std::env::remove_var(THIRD_PARTY_GRANT_ENV) },
                }
            }
        }
        let _restore = Guard(std::env::var_os(THIRD_PARTY_GRANT_ENV));

        // Absent: the variable unset must read as no grant.
        unsafe { std::env::remove_var(THIRD_PARTY_GRANT_ENV) };
        assert_eq!(
            third_party_grant_presence_from_env(),
            ThirdPartyGrantPresence::Absent
        );
        assert!(SessionTrustClass::from_env().trusted_local().is_some());

        // Present: a set marker must reach the classifier. Swept over the
        // spellings that matter, including the ones a permissive reader would
        // treat as falsy.
        for present in ["1", "true", "yes", "on", "enabled", "2", "grant-7"] {
            unsafe { std::env::set_var(THIRD_PARTY_GRANT_ENV, present) };
            assert_eq!(
                third_party_grant_presence_from_env(),
                ThirdPartyGrantPresence::Present,
                "{present:?} must reach the classifier as a grant in force"
            );
            assert!(
                SessionTrustClass::from_env().third_party_no_store().is_some(),
                "{present:?} must yield the strict class"
            );
        }

        // And the explicitly-falsy spellings still read as no grant, so the
        // assertions above are about the reader rather than about everything
        // non-empty being a grant.
        for absent in ["", "0", "false", "no", "off", " OFF "] {
            unsafe { std::env::set_var(THIRD_PARTY_GRANT_ENV, absent) };
            assert_eq!(
                third_party_grant_presence_from_env(),
                ThirdPartyGrantPresence::Absent,
                "{absent:?} must read as no grant"
            );
        }

        // A set value that is not valid Unicode is a grant in force. A reader
        // that treats any `env::var` error as unset would read it as no grant.
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let not_unicode = std::ffi::OsStr::from_bytes(b"n\xffo");
            unsafe { std::env::set_var(THIRD_PARTY_GRANT_ENV, not_unicode) };
            assert!(
                std::env::var(THIRD_PARTY_GRANT_ENV).is_err(),
                "the probe value must not be Unicode"
            );
            assert_eq!(
                third_party_grant_presence_from_env(),
                ThirdPartyGrantPresence::Present,
                "a non-Unicode marker must read as a grant in force"
            );
            assert!(SessionTrustClass::from_env().third_party_no_store().is_some());
        }
    }

    /// The OS-string classifier: unset is no grant, a recognized spelling is
    /// classified as by [`third_party_grant_presence_from_marker`], and a value
    /// that is not valid Unicode is a grant in force.
    #[test]
    fn t_a_marker_that_is_not_unicode_is_a_grant_in_force() {
        use std::ffi::OsStr;
        assert_eq!(
            third_party_grant_presence_from_os(None),
            ThirdPartyGrantPresence::Absent
        );
        assert_eq!(
            third_party_grant_presence_from_os(Some(OsStr::new("no"))),
            ThirdPartyGrantPresence::Absent
        );
        assert_eq!(
            third_party_grant_presence_from_os(Some(OsStr::new("1"))),
            ThirdPartyGrantPresence::Present
        );
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            for bytes in [&b"\xff"[..], &b"n\xffo"[..], &b"0\x80"[..]] {
                assert_eq!(
                    third_party_grant_presence_from_os(Some(OsStr::from_bytes(bytes))),
                    ThirdPartyGrantPresence::Present,
                    "{bytes:?} is not Unicode and must read as a grant in force"
                );
            }
        }
    }

    /// **The scope dimension, swept over its whole closed domain** (TPWI M17,
    /// M16 residual 3).
    ///
    /// The domain is (requested class × marker × requesting tier × trusted-scope
    /// floor). The request spellings that matter are three (none, the weak class,
    /// the strict class) plus the unrecognized case; the tiers are three; the
    /// marker and the scope floor are two each. The table below is transcribed
    /// from the doc-comment grid, which is transcribed from the requirement — the
    /// implementation lifts the floor and delegates, so the two are different
    /// shapes rather than the same computation twice.
    #[test]
    fn t_the_scope_floor_cannot_be_relaxed_by_a_lower_trust_scope() {
        use crate::policy_floor::ConfigScopeTier;
        use ThirdPartyGrantPresence::{Absent, Present};

        #[derive(Debug, Eq, PartialEq)]
        enum Expect {
            Class(&'static str),
            RelaxationUnderGrant,
            RelaxationBelowScopeFloor,
            Unknown,
        }
        use Expect::*;

        const STRICT: &str = SessionTrustClass::THIRD_PARTY_NO_STORE_ID;
        const WEAK: &str = SessionTrustClass::TRUSTED_LOCAL_ID;

        // Every tier, so "the same request from a user/org/system scope is
        // constrained identically" is asserted rather than assumed.
        let tiers = [
            ConfigScopeTier::Untrusted,
            ConfigScopeTier::InvokingUser,
            ConfigScopeTier::Configured,
        ];

        // (requested, marker, scope_floor, expected) — held for EVERY tier.
        let rows: &[(Option<&str>, ThirdPartyGrantPresence, Option<&str>, Expect)] = &[
            // THE POSITIVE CONTROL: no marker, no stricter trusted scope — the
            // weak class is honoured, from every tier including repo.
            (Some(WEAK), Absent, None, Class(WEAK)),
            (Some(WEAK), Absent, Some(WEAK), Class(WEAK)),
            // One variable changed from the control: a trusted scope requires the
            // strict class → the weak request is refused, naming the SCOPE floor.
            (Some(WEAK), Absent, Some(STRICT), RelaxationBelowScopeFloor),
            // One variable changed the other way: the marker is present → refused,
            // naming the MARKER.
            (Some(WEAK), Present, None, RelaxationUnderGrant),
            (Some(WEAK), Present, Some(WEAK), RelaxationUnderGrant),
            (Some(WEAK), Present, Some(STRICT), RelaxationUnderGrant),
            // Stricter than the floor is always allowed, from any tier.
            (Some(STRICT), Absent, None, Class(STRICT)),
            (Some(STRICT), Absent, Some(STRICT), Class(STRICT)),
            (Some(STRICT), Present, None, Class(STRICT)),
            (Some(STRICT), Present, Some(STRICT), Class(STRICT)),
            // No request: the floor decides, from either source.
            (None, Absent, None, Class(WEAK)),
            (None, Absent, Some(WEAK), Class(WEAK)),
            (None, Absent, Some(STRICT), Class(STRICT)),
            (None, Present, None, Class(STRICT)),
            (None, Present, Some(STRICT), Class(STRICT)),
            // An unrecognized REQUEST is refused in every marker/floor state, so
            // an absent floor cannot turn a typo into the weak class.
            (Some("trusted_local"), Absent, None, Unknown),
            (Some("Trusted-Local"), Absent, None, Unknown),
            (Some("trusted-local-x"), Absent, Some(STRICT), Unknown),
            (Some(""), Present, None, Unknown),
            // An unrecognized FLOOR spelling is refused rather than read as "no
            // floor" — the fail-closed direction. Without this, a typo in a
            // trusted scope's value would silently lower the floor.
            (Some(WEAK), Absent, Some("third_party_no_store"), Unknown),
            (Some(WEAK), Absent, Some("THIRD-PARTY-NO-STORE"), Unknown),
            (None, Absent, Some("nonsense"), Unknown),
        ];

        for tier in tiers {
            for (requested, marker, floor, expect) in rows {
                let request = requested.map(|id| TrustClassRequest::new(id, tier));
                let got = resolve_session_trust_class_with_scope(request, *marker, *floor);
                let actual = match &got {
                    Ok(class) => Class(class.id()),
                    Err(TrustClassRefusal::RelaxationUnderGrant { .. }) => RelaxationUnderGrant,
                    Err(TrustClassRefusal::RelaxationBelowScopeFloor { .. }) => {
                        RelaxationBelowScopeFloor
                    }
                    Err(TrustClassRefusal::Unknown(_)) => Unknown,
                };
                assert_eq!(
                    &actual, expect,
                    "tier={tier:?} requested={requested:?} marker={marker:?} floor={floor:?}"
                );
                // A refused resolution yields no class at all — never the
                // permissive one. This is M16's LP04 shape asserted at the
                // resolution site.
                if !matches!(expect, Class(_)) {
                    assert!(got.is_err(), "tier={tier:?} requested={requested:?}");
                }
            }
        }

        // 22 rows × 3 tiers. The count is asserted so a dropped row is visible;
        // the product is asserted so the sweep is over the tier dimension rather
        // than one tier repeated.
        assert_eq!(rows.len(), 22);
        assert_eq!(tiers.len(), 3);

        // The scope-floor refusal must diagnose the scope floor, not the marker.
        let refusal = resolve_session_trust_class_with_scope(
            Some(TrustClassRequest::new(WEAK, ConfigScopeTier::Untrusted)),
            Absent,
            Some(STRICT),
        )
        .expect_err("a relaxation below the scope floor must be refused");
        let rendered = refusal.to_string();
        assert!(rendered.contains("trusted-local"), "{rendered}");
        assert!(rendered.contains("third-party-no-store"), "{rendered}");
        assert!(rendered.contains("untrusted"), "{rendered}");
        assert!(
            !rendered.contains(THIRD_PARTY_GRANT_ENV),
            "a scope-floor refusal must not blame the env marker: {rendered}"
        );
        assert_eq!(
            refusal,
            TrustClassRefusal::RelaxationBelowScopeFloor {
                requested: "trusted-local",
                requesting_tier: "untrusted",
                floor: "third-party-no-store",
            }
        );

        // And the marker refusal still names the marker, so the two are
        // distinguishable from the outside.
        let marker_refusal = resolve_session_trust_class_with_scope(
            Some(TrustClassRequest::new(WEAK, ConfigScopeTier::Configured)),
            Present,
            None,
        )
        .expect_err("a relaxation under a grant must be refused");
        assert!(
            marker_refusal.to_string().contains(THIRD_PARTY_GRANT_ENV),
            "{marker_refusal}"
        );
    }

    /// The decision function is not vacuous: at one fixed call site it must
    /// both refuse (no trusted-local witness) for `Present` and accept for
    /// `Absent`. A vacuous implementation cannot make this pair green.
    #[test]
    fn t_for_session_is_not_vacuous() {
        let pairs = [
            (ThirdPartyGrantPresence::Absent, true),
            (ThirdPartyGrantPresence::Present, false),
        ];
        for (presence, expect_un_shield_available) in pairs {
            let class = SessionTrustClass::for_session(presence);
            assert_eq!(
                class.trusted_local().is_some(),
                expect_un_shield_available,
                "for_session({presence:?}) decided the wrong class"
            );
        }
    }
}
