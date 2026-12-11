// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `[monitoring]` and `[session]` configuration sections — the two the
//! third-party-grant policy floor constrains that had no schema at all.
//!
//! TPWI **M17**. The floor's key classification
//! ([`crate::policy_floor::SecurityCriticalKey`]) names `monitoring.profile`,
//! `monitoring.plaintext-artifacts`, `monitoring.record-llm-bodies` and
//! `session.trust-class`. `config-core`'s schema root is
//! `#[serde(deny_unknown_fields)]`, so a key with no schema is not merely
//! unconstrained — it makes the whole configuration file fail to load. A floor
//! over keys nobody can write is a floor over nothing, which is why these types
//! land with the floor rather than after it.
//!
//! Both sections are **security-critical in their entirety**: every key in them
//! appears in the security-critical set, so they are resolved by the monotonic
//! lattice rather than by ordinary precedence.
//!
//! Halt Discovery (HD-AREQ5) added `monitoring.record-llm-traffic-in-ahr` and
//! `monitoring.llm-traffic-max-bytes`: the opt-in to keep a session's full,
//! redacted LLM traffic in its AHR file, and its per-session cap
//! ([`AhrTrafficCapture`]; `specs/Halt-Discovery.md` § "LLM traffic capture in
//! AHR").

use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::session_trust::{SessionTrustClass, TrustedLocalWitness};

/// The `[monitoring]` section: the request-capture / artifact-writer profile.
///
/// See `platform/specs/Third-Party-Web-Integration.md` §"Data handling, no-store,
/// and redaction" for the enforced third-party profile these keys select.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct MonitoringConfig {
    /// The named capture profile.
    ///
    /// A third-party grant requires exactly
    /// [`crate::policy_floor::THIRD_PARTY_MONITORING_PROFILE`]; `--no-monitoring`
    /// requests `disabled` and is **refused** under a grant with the typed
    /// `third_party_monitoring_required` error rather than silently honoured.
    ///
    /// Free-form for the same reason `sandbox.profile` is: the profile set is an
    /// open, named artifact set, and an unknown name must be refused by the gate
    /// that cares rather than by the config parser.
    ///
    /// Key: `monitoring.profile`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,

    /// Whether the MITM / request-capture stack may write **plaintext** request
    /// and response artifacts under `plaintext/`.
    ///
    /// Unreachable under a third-party grant (TPWI round-3 finding N8).
    ///
    /// Key: `monitoring.plaintext-artifacts`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plaintext_artifacts: Option<bool>,

    /// Whether raw LLM request/response bodies are recorded.
    ///
    /// Key: `monitoring.record-llm-bodies`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record_llm_bodies: Option<bool>,

    /// Whether the session's AHR file keeps the full LLM proxy traffic: every
    /// request body and every response (a streamed response as its event
    /// sequence), redacted, linked to the `LlmRequest` events.
    ///
    /// Opt-in (off by default), and refused under a third-party grant with
    /// [`RAW_BODY_CAPTURE_FORBIDDEN_ID`], the same rule that refuses raw body
    /// capture. See `specs/Halt-Discovery.md` § "LLM traffic capture in AHR"
    /// and [`AhrTrafficCapture::resolve`].
    ///
    /// Key: `monitoring.record-llm-traffic-in-ahr`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record_llm_traffic_in_ahr: Option<bool>,

    /// The most captured LLM traffic one session's AHR file may hold. When the
    /// next exchange would pass it, the capture stops and a notice is recorded
    /// in the AHR file instead.
    ///
    /// A byte size: an integer number of bytes, or a string with a binary or
    /// decimal unit (`"2GiB"`, `"512MiB"`, `"100MB"`). Default
    /// [`DEFAULT_LLM_TRAFFIC_MAX_BYTES`] (2 GiB).
    ///
    /// Key: `monitoring.llm-traffic-max-bytes`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub llm_traffic_max_bytes: Option<ByteSize>,
}

impl MonitoringConfig {
    /// A section that asks only for the AHR traffic capture, as a launcher's
    /// `--record-llm-traffic-in-ahr` / `--llm-traffic-max-bytes` flags spell it.
    pub fn llm_traffic_request(record: bool, max_bytes: Option<ByteSize>) -> Self {
        Self {
            record_llm_traffic_in_ahr: Some(record),
            llm_traffic_max_bytes: max_bytes,
            ..Self::default()
        }
    }
}

/// The default of `monitoring.llm-traffic-max-bytes`: 2 GiB per session.
pub const DEFAULT_LLM_TRAFFIC_MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// A configured byte size: an integer number of bytes, or a string with a unit.
///
/// Both spellings are accepted because TOML has both, and a key whose type is
/// wrong fails the whole configuration file (`config-core`'s root is
/// `deny_unknown_fields` and fully typed): `llm-traffic-max-bytes = 1048576`
/// must not stop every other key from loading.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(untagged)]
pub enum ByteSize {
    /// A plain number of bytes.
    Bytes(u64),
    /// A number with a unit: `B`, `KB`/`MB`/`GB`/`TB` (powers of 1000) or
    /// `KiB`/`MiB`/`GiB`/`TiB` (powers of 1024), case-insensitive, optional
    /// whitespace between number and unit. A string without a unit is bytes.
    Text(String),
}

impl ByteSize {
    /// The size in bytes, or a description of why the spelling is not one.
    pub fn bytes(&self) -> Result<u64, String> {
        match self {
            ByteSize::Bytes(bytes) => Ok(*bytes),
            ByteSize::Text(text) => parse_byte_size(text),
        }
    }
}

/// Parse a byte-size spelling ([`ByteSize::Text`]).
pub fn parse_byte_size(text: &str) -> Result<u64, String> {
    let trimmed = text.trim();
    let split = trimmed.find(|c: char| !c.is_ascii_digit()).unwrap_or(trimmed.len());
    let (number, unit) = trimmed.split_at(split);
    if number.is_empty() {
        return Err(format!(
            "{text:?} is not a byte size: it does not start with a number"
        ));
    }
    let number: u64 = number
        .parse()
        .map_err(|error| format!("{text:?} is not a byte size: {error}"))?;
    let multiplier: u64 = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "kb" => 1_000,
        "mb" => 1_000_000,
        "gb" => 1_000_000_000,
        "tb" => 1_000_000_000_000,
        "kib" => 1 << 10,
        "mib" => 1 << 20,
        "gib" => 1 << 30,
        "tib" => 1 << 40,
        other => {
            return Err(format!(
                "{text:?} is not a byte size: unknown unit {other:?} (use B, KB, MB, GB, TB, \
                 KiB, MiB, GiB or TiB)"
            ));
        }
    };
    number
        .checked_mul(multiplier)
        .ok_or_else(|| format!("{text:?} is not a byte size: it overflows 64 bits"))
}

/// The `[session]` section.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct SessionConfig {
    /// The requested session trust class
    /// ([`crate::session_trust::SessionTrustClass::ALL_IDS`]).
    ///
    /// A **request**, not an assignment: the effective class is the maximum of
    /// this, the strictest class any trusted scope asked for, and the executor's
    /// `AH_THIRD_PARTY_GRANT` marker — see
    /// [`crate::session_trust::resolve_session_trust_class_with_scope`]. A
    /// lower-trust scope asking for a weaker class than the floor is a refusal,
    /// never a silent downgrade.
    ///
    /// Typed as a string rather than as the enum so an unrecognized spelling is
    /// refused by the resolver (which reports *which* spelling, and treats the
    /// refusal as a security decision) instead of failing schema validation for
    /// the whole file.
    ///
    /// Key: `session.trust-class`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trust_class: Option<String>,
}

// ---------------------------------------------------------------------------
// TPWI M20: the plaintext-artifact writer, made UNREPRESENTABLE
// ---------------------------------------------------------------------------

/// The stable id of the config-validation refusal the ledger names.
///
/// TPWI M20 deliverable 2: *"rejected at config-validation time with a typed
/// `plaintext_writer_forbidden` error"*. One spelling, in one place, because the
/// proxy and the in-VM capture service both report it.
pub const PLAINTEXT_WRITER_FORBIDDEN_ID: &str = "plaintext_writer_forbidden";

/// A configuration that asks for the plaintext request/response artifact writer in
/// a session whose trust class forbids it.
///
/// Typed rather than a string so a launch gate can act on the id, and carrying the
/// trust class so the diagnostic says *why* rather than only *what*.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlaintextWriterForbidden {
    /// The trust class of the session that asked, by its stable id.
    pub trust_class: &'static str,
    /// The configuration scope or flag that asked, when the caller knows it.
    ///
    /// `None` is honest rather than lazy: `raw-tls-mitm-launch` is handed a flag
    /// with no scope attached, and inventing a scope tag for it would be a field
    /// populated by a constant — a type satisfied without a requirement satisfied.
    pub requested_by: Option<String>,
}

impl PlaintextWriterForbidden {
    /// The stable, greppable identifier.
    pub const fn id(&self) -> &'static str {
        PLAINTEXT_WRITER_FORBIDDEN_ID
    }
}

impl fmt::Display for PlaintextWriterForbidden {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{id}: refusing to launch — `monitoring.plaintext-artifacts` was requested",
            id = PLAINTEXT_WRITER_FORBIDDEN_ID
        )?;
        if let Some(by) = &self.requested_by {
            write!(f, " by {by}")?;
        }
        write!(
            f,
            ", but this session's trust class is {class:?} and the plaintext \
             request/response writer does not exist for it. The writer is not disabled by a \
             flag; a {class:?} session holds no value of the type that constructs it.",
            class = self.trust_class
        )
    }
}

impl std::error::Error for PlaintextWriterForbidden {}

/// A directory the plaintext request/response artifact writer may write into.
///
/// # Why this is a type and not an `Option<PathBuf>`
///
/// TPWI M20 deliverable 2 says the writer must be *"**structurally unreachable**
/// rather than defaulted off"*. An `Option<PathBuf>` is defaulted off: every call
/// site that passes `Some(dir)` enables it, the compiler cannot tell a considered
/// `Some` from an inherited one, and both of this writer's production call sites
/// passed `Some(out_dir.join("plaintext"))` **unconditionally** — which is not even
/// defaulted off, and which contradicted
/// [`AbsentFloor::SafeValueIsTheDefault`](crate::policy_floor::AbsentFloor::SafeValueIsTheDefault)
/// on `monitoring.plaintext-artifacts`, the floor's own declaration that the
/// writer is off by default.
///
/// So the capability is carried by a **value**: private field, no public
/// constructor other than [`Self::for_trusted_local`], no `Default`, not `Clone`,
/// not `Copy`. The only way to obtain the witness that constructor needs is to
/// `match` a [`SessionTrustClass`] and land in its `TrustedLocal` arm. A
/// `third_party_no_store` session therefore does not have the writer *refused*; it
/// has no value of the type the writer requires.
///
/// # And a production caller exists
///
/// A correct mechanism nobody calls has been this campaign's recurring finding, so
/// name the callers: [`Self::resolve`] is called by
/// `llm_api_proxy::main::run_raw_tls_mitm_launch` and by
/// `ah_cli::server::in_vm_local_services`, which are the two sites that used to
/// create `plaintext/` unconditionally, and `llm_api_proxy::mitm::TlsMitmConfig`
/// takes an `Option<PlaintextArtifactDir>` so there is no other way to reach
/// `PlaintextRecorder`.
#[derive(Debug)]
pub struct PlaintextArtifactDir {
    dir: PathBuf,
    /// The cap on the bodies the writer keeps (`specs/LLM-Request-Capture.md`
    /// LRC-AREQ8, `llm-proxy.capture-max-bytes`); `None` is uncapped.
    max_bytes: Option<u64>,
    /// Whether an exchange's files are removed once its events went to a
    /// connected recorder (LRC-AREQ8); the capture wrapper turns it on.
    remove_recorded: bool,
    /// Private, unit-valued: blocks struct-literal construction from any other
    /// module or crate.
    _sealed: (),
}

impl PlaintextArtifactDir {
    /// The only constructor, and it requires the trusted-local witness.
    ///
    /// Taking the witness by reference rather than consuming it is deliberate: the
    /// witness is neither `Clone` nor `Copy`, so consuming it would mean a caller
    /// could construct exactly one of these per session and the second capability
    /// that needs the same witness (the response-path un-shield) would be
    /// unreachable.
    pub fn for_trusted_local(_witness: &TrustedLocalWitness, dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            max_bytes: None,
            remove_recorded: false,
            _sealed: (),
        }
    }

    /// Cap the bodies the writer keeps at `max_bytes`: past it the oldest
    /// exchanges are evicted first (LRC-AREQ8).
    #[must_use]
    pub fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = Some(max_bytes);
        self
    }

    /// The cap [`Self::with_max_bytes`] set, if any.
    pub fn max_bytes(&self) -> Option<u64> {
        self.max_bytes
    }

    /// Remove an exchange's files once its events went to a connected
    /// recorder, whose fallback is their only reader (LRC-AREQ8).
    #[must_use]
    pub fn removing_recorded_exchanges(mut self) -> Self {
        self.remove_recorded = true;
        self
    }

    /// Whether [`Self::removing_recorded_exchanges`] was asked for.
    pub fn removes_recorded_exchanges(&self) -> bool {
        self.remove_recorded
    }

    /// Decide whether the plaintext writer runs, from the session trust class and
    /// the resolved `[monitoring]` configuration.
    ///
    /// | trust class | `plaintext-artifacts` | result |
    /// |---|---|---|
    /// | `trusted-local` | `Some(true)` | `Ok(Some(dir))` |
    /// | `trusted-local` | `Some(false)` / absent | `Ok(None)` — the key's declared default |
    /// | `third-party-no-store` | `Some(true)` | **`Err(PlaintextWriterForbidden)`** |
    /// | `third-party-no-store` | `Some(false)` / absent | `Ok(None)` — absent at boot |
    ///
    /// The two `Ok(None)` rows are different facts and that is why both are
    /// spelled out. For a trusted-local session the absent case is the key's
    /// documented default, which the floor already declares and which neither
    /// production call site honoured. For a third-party session it is the
    /// fail-closed state the ledger asks to be *"asserted absent at session
    /// boot"*: there is nothing to refuse, because nothing asked, and the writer
    /// is simply not there.
    ///
    /// The refusal is returned rather than clamped. *"Each item a hard launch gate
    /// that refuses rather than downgrades"* is the floor's requirement, and a
    /// silent downgrade is exactly how a reviewer concludes the writer was off when
    /// it was asked for.
    pub fn resolve(
        trust: &SessionTrustClass,
        monitoring: &MonitoringConfig,
        dir: impl Into<PathBuf>,
        requested_by: Option<&str>,
    ) -> Result<Option<Self>, PlaintextWriterForbidden> {
        let requested = monitoring.plaintext_artifacts.unwrap_or(false);
        match trust {
            SessionTrustClass::TrustedLocal(witness) => {
                if requested {
                    Ok(Some(Self::for_trusted_local(witness, dir)))
                } else {
                    Ok(None)
                }
            }
            SessionTrustClass::ThirdPartyNoStore(_) => {
                if requested {
                    Err(PlaintextWriterForbidden {
                        trust_class: trust.id(),
                        requested_by: requested_by.map(ToOwned::to_owned),
                    })
                } else {
                    Ok(None)
                }
            }
        }
    }

    /// The directory the writer may use.
    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

// ---------------------------------------------------------------------------
// TPWI M20: raw LLM body capture — opt-in only AND grant-bound
// ---------------------------------------------------------------------------

/// The stable id of the raw-body-capture refusal.
///
/// The TPWI M20 ledger calls this control `ahr_raw_body_capture`. **That is not
/// its spelling in this codebase**, and the reconciliation is written here rather
/// than left for a reader to work out: the key is
/// [`MonitoringConfig::record_llm_bodies`] (`monitoring.record-llm-bodies`), which
/// `ah_config_types::policy_floor` has pinned to `false` under a grant since M17,
/// and its production consumer is `llm_api_proxy`'s `RequestRecordTee` — the
/// `<out-dir>/requests.jsonl` sink, whose `CapturedRequest::full_body` field is the
/// **complete request payload**. One key, one consumer, one id.
pub const RAW_BODY_CAPTURE_FORBIDDEN_ID: &str = "ahr_raw_body_capture_forbidden";

/// A configuration that asks for raw LLM request/response body capture in a
/// session whose trust class forbids it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RawBodyCaptureForbidden {
    /// The configuration key that asked for raw bodies:
    /// [`RECORD_LLM_BODIES_KEY`] (the `requests.jsonl` sink) or
    /// [`RECORD_LLM_TRAFFIC_IN_AHR_KEY`] (the AHR traffic capture). One rule
    /// and one id refuse both (`specs/Halt-Discovery.md` § "LLM traffic
    /// capture in AHR").
    pub key: &'static str,
    /// The trust class of the session that asked, by its stable id.
    pub trust_class: &'static str,
    /// What asked, when the caller knows.
    pub requested_by: Option<String>,
}

impl RawBodyCaptureForbidden {
    /// The stable, greppable identifier.
    pub const fn id(&self) -> &'static str {
        RAW_BODY_CAPTURE_FORBIDDEN_ID
    }
}

impl fmt::Display for RawBodyCaptureForbidden {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{id}: refusing to launch — raw LLM request-body capture \
             (`{key}`) was requested",
            id = RAW_BODY_CAPTURE_FORBIDDEN_ID,
            key = self.key
        )?;
        if let Some(by) = &self.requested_by {
            write!(f, " by {by}")?;
        }
        write!(
            f,
            ", but this session's trust class is {class:?}. The recorded payload is the \
             COMPLETE request body, so a third-party-grant session recording one would store \
             exactly the third-party payloads the Mode B no-store claim says it does not.",
            class = self.trust_class
        )
    }
}

impl std::error::Error for RawBodyCaptureForbidden {}

/// A path the raw-body request recorder may write to.
///
/// Same shape as [`PlaintextArtifactDir`] and for the same reason: the capability
/// is a value whose only constructor requires the trusted-local witness, so a
/// `third_party_no_store` session holds nothing to put here.
#[derive(Debug)]
pub struct RawBodyCaptureSink {
    path: PathBuf,
    _sealed: (),
}

impl RawBodyCaptureSink {
    /// The only constructor.
    pub fn for_trusted_local(_witness: &TrustedLocalWitness, path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            _sealed: (),
        }
    }

    /// Decide whether the recorder runs.
    ///
    /// # The two conjuncts, and why each has its own input
    ///
    /// The ledger requires raw body capture to be *"opt-in only **and**
    /// grant-bound"*. That is a compound condition, and *"each conjunct needs its
    /// own negative control or one is vacuous"* — so each gets its own input here,
    /// and neither can stand in for the other:
    ///
    /// - **opt-in only** is `opted_in`, which the proxy sets from `--agent`. With
    ///   it false the recorder does not run **whatever the configuration says** —
    ///   a config file cannot turn raw body capture on for a session that did not
    ///   ask for it. Negative control: `record-llm-bodies = true` with
    ///   `opted_in = false` yields `None`, in both trust classes.
    /// - **grant-bound** is the trust class. With `opted_in` true and the strict
    ///   class, this is a typed **refusal** rather than a silent downgrade.
    ///   Negative control: the same opt-in with no grant is honoured.
    ///
    /// Configuration can only ever *disable*: `record-llm-bodies = false`
    /// overrides the opt-in. That direction is safe by construction.
    ///
    /// # But no production caller supplies it, and this doc used to claim otherwise
    ///
    /// The sentence that stood here — *"it is what lets an operator turn the sink
    /// off fleet-wide without touching the flag"* — described a capability the
    /// call sites deny. **Every production `MonitoringConfig` is synthesised**:
    /// `llm-api-proxy`'s launcher passes `record_llm_bodies: None` (and
    /// `profile: None`), and `ah-cli`'s in-VM capture service does the same.
    /// `config.monitoring()` has no callers anywhere in the workspace, and
    /// `llm-api-proxy` depends on `ah-config-types` but **not** on `config-core`,
    /// so the proxy process cannot read the configuration hierarchy at all. There
    /// is therefore no path by which an operator's `[monitoring]` section reaches
    /// this parameter today.
    ///
    /// So of this function's three inputs, **two are live in production** (the
    /// `--agent` opt-in and the session trust class) and the third is dead. The
    /// `2 × 3 × 2` sweep below proves the decision is right over all three; it
    /// says nothing about which of them a caller varies. That gap is TPWI M20
    /// residual 2, widened by M20's independent verification from
    /// "`monitoring.profile` has no consumer" to "no `[monitoring]` key has one",
    /// and it is the campaign's "correct mechanism nobody calls" shape at the
    /// config-key level — found by auditing the call sites, which is what no
    /// census row in M20's table did.
    pub fn resolve(
        trust: &SessionTrustClass,
        monitoring: &MonitoringConfig,
        opted_in: bool,
        path: impl Into<PathBuf>,
        requested_by: Option<&str>,
    ) -> Result<Option<Self>, RawBodyCaptureForbidden> {
        let effective = opted_in && monitoring.record_llm_bodies != Some(false);
        if !effective {
            return Ok(None);
        }
        match trust {
            SessionTrustClass::TrustedLocal(witness) => {
                Ok(Some(Self::for_trusted_local(witness, path)))
            }
            SessionTrustClass::ThirdPartyNoStore(_) => Err(RawBodyCaptureForbidden {
                key: RECORD_LLM_BODIES_KEY,
                trust_class: trust.id(),
                requested_by: requested_by.map(ToOwned::to_owned),
            }),
        }
    }

    /// The sink path.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// The dotted key of [`MonitoringConfig::record_llm_bodies`].
pub const RECORD_LLM_BODIES_KEY: &str = "monitoring.record-llm-bodies";

/// The dotted key of [`MonitoringConfig::record_llm_traffic_in_ahr`].
pub const RECORD_LLM_TRAFFIC_IN_AHR_KEY: &str = "monitoring.record-llm-traffic-in-ahr";

/// The dotted key of [`MonitoringConfig::llm_traffic_max_bytes`].
pub const LLM_TRAFFIC_MAX_BYTES_KEY: &str = "monitoring.llm-traffic-max-bytes";

// ---------------------------------------------------------------------------
// Halt Discovery (HD-AREQ5): the full LLM traffic in the session's AHR file
// ---------------------------------------------------------------------------

/// Why a `[monitoring]` traffic-capture configuration cannot be honoured.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AhrTrafficCaptureError {
    /// The session is under a third-party grant: refused with the raw-body
    /// rule and id ([`RAW_BODY_CAPTURE_FORBIDDEN_ID`]).
    Forbidden(RawBodyCaptureForbidden),
    /// `llm-traffic-max-bytes` is not a byte size.
    InvalidMaxBytes(String),
}

impl fmt::Display for AhrTrafficCaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Forbidden(refusal) => refusal.fmt(f),
            Self::InvalidMaxBytes(reason) => {
                write!(f, "`{LLM_TRAFFIC_MAX_BYTES_KEY}`: {reason}")
            }
        }
    }
}

impl std::error::Error for AhrTrafficCaptureError {}

/// Permission to write a session's full LLM traffic into its AHR file, with
/// the per-session size cap.
///
/// Shaped like [`RawBodyCaptureSink`] and for the same reason: the traffic is
/// the complete request and response payloads, which a `third_party_no_store`
/// session must not store, so the value's only constructor takes the
/// trusted-local witness and a third-party session holds nothing to capture
/// with. `specs/Halt-Discovery.md` § "LLM traffic capture in AHR": *"Sessions
/// under a third-party grant are refused, with the same rule and error that
/// already refuse raw body capture (`ahr_raw_body_capture_forbidden`)."*
#[derive(Debug)]
pub struct AhrTrafficCapture {
    max_bytes: u64,
    _sealed: (),
}

impl AhrTrafficCapture {
    /// The only constructor.
    pub fn for_trusted_local(_witness: &TrustedLocalWitness, max_bytes: u64) -> Self {
        Self {
            max_bytes,
            _sealed: (),
        }
    }

    /// Decide whether the capture runs.
    ///
    /// | `record-llm-traffic-in-ahr` | trust class | result |
    /// |---|---|---|
    /// | `Some(true)` | `trusted-local` | `Ok(Some(capture))` |
    /// | `Some(true)` | `third-party-no-store` | **`Err(Forbidden)`** |
    /// | `Some(false)` / absent | either | `Ok(None)`: the key's default is off |
    ///
    /// A malformed `llm-traffic-max-bytes` is an error only when the capture
    /// would run: it is the capture's own setting, and a session that does not
    /// capture has nothing to bound.
    pub fn resolve(
        trust: &SessionTrustClass,
        monitoring: &MonitoringConfig,
        requested_by: Option<&str>,
    ) -> Result<Option<Self>, AhrTrafficCaptureError> {
        if monitoring.record_llm_traffic_in_ahr != Some(true) {
            return Ok(None);
        }
        match trust {
            SessionTrustClass::TrustedLocal(witness) => {
                let max_bytes = match &monitoring.llm_traffic_max_bytes {
                    Some(size) => size.bytes().map_err(AhrTrafficCaptureError::InvalidMaxBytes)?,
                    None => DEFAULT_LLM_TRAFFIC_MAX_BYTES,
                };
                Ok(Some(Self::for_trusted_local(witness, max_bytes)))
            }
            SessionTrustClass::ThirdPartyNoStore(_) => {
                Err(AhrTrafficCaptureError::Forbidden(RawBodyCaptureForbidden {
                    key: RECORD_LLM_TRAFFIC_IN_AHR_KEY,
                    trust_class: trust.id(),
                    requested_by: requested_by.map(ToOwned::to_owned),
                }))
            }
        }
    }

    /// The per-session cap on captured traffic, in bytes.
    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy_floor::{SecurityCriticalKey, THIRD_PARTY_MONITORING_PROFILE};
    use crate::session_trust::ThirdPartyGrantPresence;

    /// Every key these two sections declare is in the security-critical set, and
    /// the dotted spellings the floor uses are the ones serde actually produces.
    ///
    /// The second half is the load-bearing one: the floor looks keys up by dotted
    /// path against `config-core`'s merged JSON, so a `rename_all` that produced
    /// `plaintext_artifacts` instead of `plaintext-artifacts` would leave the key
    /// permanently unset — a floor that silently never fires. Round-tripping the
    /// struct through JSON is the only check that models that.
    #[test]
    fn t_monitoring_and_session_keys_serialize_to_their_floor_spellings() {
        let monitoring = MonitoringConfig {
            profile: Some(THIRD_PARTY_MONITORING_PROFILE.to_string()),
            plaintext_artifacts: Some(false),
            record_llm_bodies: Some(false),
            record_llm_traffic_in_ahr: Some(false),
            llm_traffic_max_bytes: Some(ByteSize::Text("2GiB".to_string())),
        };
        let json = serde_json::to_value(&monitoring).expect("serializes");
        let object = json.as_object().expect("an object");
        // Five keys, all present, all spelled as the floor's dotted suffixes.
        assert_eq!(object.len(), 5);
        for suffix in [
            "profile",
            "plaintext-artifacts",
            "record-llm-bodies",
            "record-llm-traffic-in-ahr",
            "llm-traffic-max-bytes",
        ] {
            assert!(object.contains_key(suffix), "missing {suffix}: {json}");
            let dotted = format!("monitoring.{suffix}");
            assert!(
                SecurityCriticalKey::from_dotted(&dotted).is_some(),
                "{dotted} is not in the security-critical set"
            );
        }

        let session = SessionConfig {
            trust_class: Some(
                crate::session_trust::SessionTrustClass::THIRD_PARTY_NO_STORE_ID.to_string(),
            ),
        };
        let json = serde_json::to_value(&session).expect("serializes");
        let object = json.as_object().expect("an object");
        assert_eq!(object.len(), 1);
        assert!(object.contains_key("trust-class"), "{json}");
        assert!(SecurityCriticalKey::from_dotted("session.trust-class").is_some());
    }

    /// An empty section serializes to `{}` rather than to explicit nulls, so a
    /// scope that declares `[monitoring]` and nothing else does not *request* a
    /// value it never wrote. A null request would read as a relaxation to the
    /// floor's default rather than as an absence.
    #[test]
    fn t_an_empty_section_requests_nothing() {
        assert_eq!(
            serde_json::to_value(MonitoringConfig::default()).expect("serializes"),
            serde_json::json!({})
        );
        assert_eq!(
            serde_json::to_value(SessionConfig::default()).expect("serializes"),
            serde_json::json!({})
        );
    }

    fn trusted() -> SessionTrustClass {
        SessionTrustClass::for_session(ThirdPartyGrantPresence::Absent)
    }
    fn third_party() -> SessionTrustClass {
        SessionTrustClass::for_session(ThirdPartyGrantPresence::Present)
    }
    fn asking(plaintext_artifacts: Option<bool>) -> MonitoringConfig {
        MonitoringConfig {
            profile: None,
            plaintext_artifacts,
            ..MonitoringConfig::default()
        }
    }

    /// **The whole decision table, swept** — a closed domain (2 trust classes × 3
    /// `plaintext-artifacts` states), so it gets an exhaustive sweep against a table
    /// transcribed from the doc-comment grid rather than hand-picked examples.
    ///
    /// The two `Ok(None)` rows per class are kept distinct in the expectation, so a
    /// row that flipped from "absent" to "refused" (or the reverse) is visible.
    #[test]
    fn t_the_plaintext_writer_decision_table_is_swept() {
        #[derive(Debug, Eq, PartialEq)]
        enum Expect {
            Writes,
            Absent,
            Forbidden,
        }
        use Expect::*;

        let rows: &[(&str, Option<bool>, Expect)] = &[
            // Trusted local: the writer exists, and only when asked for.
            ("trusted-local", Some(true), Writes),
            ("trusted-local", Some(false), Absent),
            // The key's DECLARED default (`AbsentFloor::SafeValueIsTheDefault`),
            // which neither production call site honoured before M20.
            ("trusted-local", None, Absent),
            // Third party: asking is a typed refusal, not a silent downgrade.
            ("third-party-no-store", Some(true), Forbidden),
            ("third-party-no-store", Some(false), Absent),
            ("third-party-no-store", None, Absent),
        ];

        for (class_id, requested, expect) in rows {
            let trust = SessionTrustClass::from_id(class_id).expect("canonical class id");
            let got = PlaintextArtifactDir::resolve(
                &trust,
                &asking(*requested),
                "/tmp/does-not-have-to-exist/plaintext",
                Some("command-line"),
            );
            let actual = match &got {
                Ok(Some(resolved)) => {
                    assert_eq!(
                        resolved.dir(),
                        Path::new("/tmp/does-not-have-to-exist/plaintext"),
                        "the resolved directory must be the one asked for"
                    );
                    Writes
                }
                Ok(None) => Absent,
                Err(_) => Forbidden,
            };
            assert_eq!(
                &actual, expect,
                "class={class_id} plaintext-artifacts={requested:?}"
            );
        }
        // 2 classes × 3 states. Asserted so a dropped row is visible, and asserted
        // as a product so the sweep is over both dimensions rather than one
        // repeated.
        assert_eq!(rows.len(), 2 * 3);
        assert_eq!(SessionTrustClass::ALL_IDS.len(), 2);

        // `resolve` DOES NOT CREATE the directory. The refusal above is worth
        // nothing if the artefact it exists to prevent has already been made, which
        // is M16's CA-private-key defect in another costume — so the check counts
        // the artefact rather than reading the verdict.
        let scratch = tempfile::tempdir().expect("tempdir");
        let dir = scratch.path().join("plaintext");
        for (class_id, requested) in [
            ("third-party-no-store", Some(true)),
            ("third-party-no-store", None),
            ("trusted-local", Some(true)),
            ("trusted-local", None),
        ] {
            let trust = SessionTrustClass::from_id(class_id).expect("id");
            let _ = PlaintextArtifactDir::resolve(&trust, &asking(requested), &dir, None);
            assert!(
                !dir.exists(),
                "resolve must not create {} (class={class_id})",
                dir.display()
            );
        }
    }

    /// The refusal names the trust class, the key and the id — and does **not**
    /// claim the writer was "disabled", because it was not: it is absent.
    #[test]
    fn t_the_plaintext_writer_refusal_diagnoses_itself() {
        let refusal = PlaintextArtifactDir::resolve(
            &third_party(),
            &asking(Some(true)),
            "/tmp/plaintext",
            Some("repo scope"),
        )
        .expect_err("a third-party session asking for the writer must be refused");
        assert_eq!(refusal.id(), "plaintext_writer_forbidden");
        assert_eq!(refusal.trust_class, "third-party-no-store");
        assert_eq!(refusal.requested_by.as_deref(), Some("repo scope"));
        let rendered = refusal.to_string();
        for fragment in [
            "plaintext_writer_forbidden",
            "monitoring.plaintext-artifacts",
            "third-party-no-store",
            "by repo scope",
        ] {
            assert!(
                rendered.contains(fragment),
                "{fragment} missing: {rendered}"
            );
        }

        // An unknown requester is rendered without inventing one. Asserted as the
        // DIFFERENCE between the two renderings rather than as the absence of the
        // substring " by ", which the body of the message legitimately contains
        // ("not disabled by a flag") — the first draft of this assertion looked for
        // " by " and failed against correct output, which is the broken-instrument
        // shape one level down.
        let anonymous = PlaintextArtifactDir::resolve(
            &third_party(),
            &asking(Some(true)),
            "/tmp/plaintext",
            None,
        )
        .expect_err("still refused");
        assert_eq!(anonymous.requested_by, None);
        assert!(!anonymous.to_string().contains("repo scope"), "{anonymous}");
        assert_eq!(
            rendered.replace(" by repo scope", ""),
            anonymous.to_string(),
            "the two renderings must differ in EXACTLY the requester clause"
        );
    }

    /// The decision is **not vacuous**: at one fixed configuration it must refuse
    /// for the third-party class and accept for the trusted one. A vacuous
    /// implementation cannot make this pair green, because both calls compute the
    /// same answer.
    ///
    /// This is census axis 5's general detector, and it is the control the table
    /// sweep above cannot be without: six refusals are equally consistent with a
    /// function that refuses everything.
    #[test]
    fn t_the_plaintext_writer_decision_is_not_vacuous() {
        let asked = asking(Some(true));
        assert!(
            PlaintextArtifactDir::resolve(&trusted(), &asked, "/tmp/p", None)
                .expect("a trusted-local session may write plaintext artifacts")
                .is_some()
        );
        assert!(
            PlaintextArtifactDir::resolve(&third_party(), &asked, "/tmp/p", None).is_err(),
            "the same configuration must be refused for a third-party session"
        );
    }

    /// The witness constructor is the only one, and it is reachable exactly from
    /// the `TrustedLocal` arm — which is the property the whole type rests on, so it
    /// is asserted rather than left to the reader of the doc comment.
    #[test]
    fn t_only_a_trusted_local_witness_constructs_the_writer_directory() {
        let trusted = trusted();
        let witness = trusted.trusted_local().expect("a trusted-local class yields the witness");
        let dir = PlaintextArtifactDir::for_trusted_local(witness, "/tmp/plaintext");
        assert_eq!(dir.dir(), Path::new("/tmp/plaintext"));

        // And the third-party class yields none, so `for_trusted_local` has no
        // argument available for such a session.
        assert!(
            third_party().trusted_local().is_none(),
            "a third-party session must hold no trusted-local witness"
        );
    }

    /// **The compound condition, with a negative control per conjunct.**
    ///
    /// *"Opt-in only AND grant-bound"* is two claims, and the standard's rule is
    /// that each needs its own negative control or one is vacuous. The sweep below
    /// is over (opt-in × `record-llm-bodies` × trust class) = 2 × 3 × 2, so each
    /// conjunct is varied with the other held fixed.
    #[test]
    fn t_raw_body_capture_is_opt_in_only_and_grant_bound() {
        #[derive(Debug, Eq, PartialEq)]
        enum Expect {
            Records,
            Absent,
            Forbidden,
        }
        use Expect::*;

        fn monitoring(record_llm_bodies: Option<bool>) -> MonitoringConfig {
            MonitoringConfig {
                profile: None,
                record_llm_bodies,
                ..MonitoringConfig::default()
            }
        }

        let rows: &[(&str, bool, Option<bool>, Expect)] = &[
            // ---- OPT-IN ONLY: without the flag, nothing records, WHATEVER the
            // configuration says. These four rows are the conjunct's negative
            // control, and the two `Some(true)` ones are the load-bearing pair: a
            // config file must not be able to turn raw capture on.
            ("trusted-local", false, None, Absent),
            ("trusted-local", false, Some(true), Absent),
            ("third-party-no-store", false, None, Absent),
            ("third-party-no-store", false, Some(true), Absent),
            // ---- GRANT-BOUND: with the flag, the trust class decides. The first
            // row is the conjunct's positive control — without it the refusal is
            // consistent with a sink that never records.
            ("trusted-local", true, None, Records),
            ("trusted-local", true, Some(true), Records),
            ("third-party-no-store", true, None, Forbidden),
            ("third-party-no-store", true, Some(true), Forbidden),
            // ---- CONFIGURATION MAY ONLY DISABLE. `Some(false)` overrides the
            // opt-in in both classes, so the direction is safe by construction and
            // the refusal above is not reachable by turning it off.
            ("trusted-local", true, Some(false), Absent),
            ("third-party-no-store", true, Some(false), Absent),
            ("trusted-local", false, Some(false), Absent),
            ("third-party-no-store", false, Some(false), Absent),
        ];

        for (class_id, opted_in, configured, expect) in rows {
            let trust = SessionTrustClass::from_id(class_id).expect("canonical class id");
            let got = RawBodyCaptureSink::resolve(
                &trust,
                &monitoring(*configured),
                *opted_in,
                "/tmp/requests.jsonl",
                Some("--agent"),
            );
            let actual = match &got {
                Ok(Some(sink)) => {
                    assert_eq!(sink.path(), Path::new("/tmp/requests.jsonl"));
                    Records
                }
                Ok(None) => Absent,
                Err(_) => Forbidden,
            };
            assert_eq!(
                &actual, expect,
                "class={class_id} opted_in={opted_in} record-llm-bodies={configured:?}"
            );
        }
        // 2 opt-in states × 3 config states × 2 classes.
        assert_eq!(rows.len(), 2 * 3 * 2);

        // The refusal diagnoses itself, and names the key the floor pins rather
        // than the ledger's prose spelling.
        let refusal = RawBodyCaptureSink::resolve(
            &third_party(),
            &monitoring(None),
            true,
            "/tmp/requests.jsonl",
            Some("--agent"),
        )
        .expect_err("a granted session opting in must be refused");
        assert_eq!(refusal.id(), "ahr_raw_body_capture_forbidden");
        let rendered = refusal.to_string();
        for fragment in [
            "ahr_raw_body_capture_forbidden",
            "monitoring.record-llm-bodies",
            "third-party-no-store",
            "--agent",
        ] {
            assert!(
                rendered.contains(fragment),
                "{fragment} missing: {rendered}"
            );
        }
        // And the key the diagnostic names IS the security-critical one the floor
        // pins, checked against the floor's own table rather than claimed.
        assert!(
            SecurityCriticalKey::from_dotted("monitoring.record-llm-bodies").is_some(),
            "the key this control names must be in the security-critical set"
        );
    }

    fn traffic(record: Option<bool>, max_bytes: Option<ByteSize>) -> MonitoringConfig {
        MonitoringConfig {
            record_llm_traffic_in_ahr: record,
            llm_traffic_max_bytes: max_bytes,
            ..MonitoringConfig::default()
        }
    }

    /// HD-AREQ5's decision table, swept over (record × trust class): the
    /// capture runs only when asked for in a trusted-local session, and a
    /// third-party session that asks is refused with the raw-body id rather
    /// than silently not captured.
    #[test]
    fn t_ahr_traffic_capture_is_opt_in_and_refused_under_a_grant() {
        #[derive(Debug, Eq, PartialEq)]
        enum Expect {
            Captures,
            Absent,
            Forbidden,
        }
        use Expect::*;
        let rows: &[(&str, Option<bool>, Expect)] = &[
            ("trusted-local", Some(true), Captures),
            ("trusted-local", Some(false), Absent),
            ("trusted-local", None, Absent),
            ("third-party-no-store", Some(true), Forbidden),
            ("third-party-no-store", Some(false), Absent),
            ("third-party-no-store", None, Absent),
        ];
        for (class_id, record, expect) in rows {
            let trust = SessionTrustClass::from_id(class_id).expect("canonical class id");
            let actual = match AhrTrafficCapture::resolve(&trust, &traffic(*record, None), None) {
                Ok(Some(capture)) => {
                    assert_eq!(capture.max_bytes(), DEFAULT_LLM_TRAFFIC_MAX_BYTES);
                    Captures
                }
                Ok(None) => Absent,
                Err(AhrTrafficCaptureError::Forbidden(_)) => Forbidden,
                Err(other) => panic!("unexpected {other:?}"),
            };
            assert_eq!(&actual, expect, "class={class_id} record={record:?}");
        }
        assert_eq!(rows.len(), 2 * 3);

        // The refusal is the raw-body rule's, naming this key.
        let refusal = AhrTrafficCapture::resolve(
            &third_party(),
            &traffic(Some(true), None),
            Some("--record-llm-traffic-in-ahr"),
        )
        .expect_err("a granted session asking for the capture must be refused");
        let AhrTrafficCaptureError::Forbidden(forbidden) = &refusal else {
            panic!("expected the raw-body refusal, got {refusal:?}");
        };
        assert_eq!(forbidden.id(), "ahr_raw_body_capture_forbidden");
        let rendered = refusal.to_string();
        for fragment in [
            "ahr_raw_body_capture_forbidden",
            "monitoring.record-llm-traffic-in-ahr",
            "third-party-no-store",
            "--record-llm-traffic-in-ahr",
        ] {
            assert!(
                rendered.contains(fragment),
                "{fragment} missing: {rendered}"
            );
        }
        assert!(
            SecurityCriticalKey::from_dotted(RECORD_LLM_TRAFFIC_IN_AHR_KEY).is_some()
                && SecurityCriticalKey::from_dotted(LLM_TRAFFIC_MAX_BYTES_KEY).is_some(),
            "both traffic keys must be in the security-critical set"
        );
    }

    /// The cap is read from the configuration, and a malformed cap fails the
    /// capture rather than silently falling back to the default.
    #[test]
    fn t_ahr_traffic_capture_reads_and_validates_its_cap() {
        let capture = AhrTrafficCapture::resolve(
            &trusted(),
            &traffic(Some(true), Some(ByteSize::Text("64KiB".to_string()))),
            None,
        )
        .expect("valid")
        .expect("captures");
        assert_eq!(capture.max_bytes(), 64 * 1024);
        let error = AhrTrafficCapture::resolve(
            &trusted(),
            &traffic(Some(true), Some(ByteSize::Text("lots".to_string()))),
            None,
        )
        .expect_err("a malformed cap is refused");
        assert!(
            matches!(error, AhrTrafficCaptureError::InvalidMaxBytes(_)),
            "{error:?}"
        );
        assert!(
            error.to_string().contains("monitoring.llm-traffic-max-bytes"),
            "{error}"
        );
        // Not capturing: the cap is not consulted.
        assert!(
            AhrTrafficCapture::resolve(
                &trusted(),
                &traffic(Some(false), Some(ByteSize::Text("lots".to_string()))),
                None,
            )
            .expect("not capturing")
            .is_none()
        );
    }

    #[test]
    fn t_byte_sizes_parse_both_spellings() {
        for (text, bytes) in [
            ("2GiB", 2 * 1024 * 1024 * 1024),
            ("512 MiB", 512 * 1024 * 1024),
            ("100MB", 100_000_000),
            ("1kb", 1_000),
            ("4096", 4096),
            ("10B", 10),
        ] {
            assert_eq!(parse_byte_size(text), Ok(bytes), "{text}");
        }
        for bad in ["", "GiB", "2 parsecs", "-1", "99999999999999999999TiB"] {
            assert!(parse_byte_size(bad).is_err(), "{bad} must be refused");
        }
        // Both TOML spellings deserialize.
        let config: MonitoringConfig =
            serde_json::from_value(serde_json::json!({"llm-traffic-max-bytes": 1024}))
                .expect("integer");
        assert_eq!(config.llm_traffic_max_bytes, Some(ByteSize::Bytes(1024)));
        let config: MonitoringConfig =
            serde_json::from_value(serde_json::json!({"llm-traffic-max-bytes": "1KiB"}))
                .expect("string");
        assert_eq!(
            config.llm_traffic_max_bytes.map(|size| size.bytes()),
            Some(Ok(1024))
        );
    }
}
