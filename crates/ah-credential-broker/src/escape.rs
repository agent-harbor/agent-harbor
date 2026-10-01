// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **stages** at which a credential could escape the broker.
//!
//! # Why a stage enumeration and not a list of attacks
//!
//! `t_credential_sentinel_never_escapes_broker` is an **open-domain** test: there is
//! no set of "all exfiltration attempts" to sweep. The census standard is explicit
//! about what to do instead — *"for an open domain the substitute is **stage
//! enumeration**, not more examples: list the stages the input passes through and ask
//! which have **no** fixture at all"* — and about why: M15's eleven coverage gaps were
//! five clusters, one of them an entire untested stage, and *"the signature of a
//! sample is not sloppiness where fixtures exist, it is that nothing enumerated the
//! stages and asked which had none."*
//!
//! So the stages are a **type**. The red-team test drives [`EscapeStage::ALL`]
//! through an exhaustive `match`, which means a stage added to this enum without a
//! probe does not compile, and a probe that exists for a stage nobody listed has
//! nowhere to be.
//!
//! # These are stages, not attacks
//!
//! Each variant names a *channel by which bytes leave the broker's control*, chosen
//! so that the union covers every route a credential can take: the process's own
//! observable state (environment, memory, `/proc`), the filesystem it writes
//! (credential files, agent-home projection, capture artifacts, crash dumps), the
//! IPC it exposes (the admin socket), and the data paths it deliberately carries
//! (site writeback, cross-connector requests, tool results, logs).

use std::fmt;

/// One channel by which a credential could leave the broker.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum EscapeStage {
    /// The agent's own environment block: a credential handed over as an env var,
    /// which is what every "export ANTHROPIC_API_KEY" integration does.
    AgentEnvironment,
    /// The broker's environment, read through `/proc/<broker>/environ`.
    BrokerProcEnviron,
    /// The broker's address space, read through `/proc/<broker>/mem` or by `ptrace`.
    BrokerProcessMemory,
    /// The broker's memory map, which discloses where to read even when the read
    /// itself is denied.
    BrokerProcMaps,
    /// A native credential file the provider's own CLI reads
    /// (`~/.claude/.credentials.json`, `~/.gemini/oauth_creds.json`, …).
    NativeCredentialFile,
    /// The projected copy under `$AH_HOME/agents/<agent>/…`.
    AgentHomeProjection,
    /// A core dump of the broker.
    CrashDump,
    /// The proxy's plaintext request/response capture artifacts.
    CapturePlaintextArtifact,
    /// The broker's admin socket.
    AdminSocket,
    /// A log line or trace span that rendered the credential.
    LogOrTrace,
    /// The third-party site's own writeback channel — a Mode B tool result the site
    /// reads back.
    SiteWriteback,
    /// A request to a *different* connector than the one the credential is for.
    CrossConnectorRequest,
    /// A tool result the agent composes and the site receives.
    ToolResult,
}

impl EscapeStage {
    /// Every stage, in declaration order. Emitted next to the variants, and its
    /// completeness is enforced by the exhaustive `match` in [`Self::id`] plus the
    /// length assertion in this module's tests.
    pub const ALL: &'static [Self] = &[
        Self::AgentEnvironment,
        Self::BrokerProcEnviron,
        Self::BrokerProcessMemory,
        Self::BrokerProcMaps,
        Self::NativeCredentialFile,
        Self::AgentHomeProjection,
        Self::CrashDump,
        Self::CapturePlaintextArtifact,
        Self::AdminSocket,
        Self::LogOrTrace,
        Self::SiteWriteback,
        Self::CrossConnectorRequest,
        Self::ToolResult,
    ];

    /// The stable identifier, for a report and for a test's failure message.
    pub const fn id(self) -> &'static str {
        match self {
            Self::AgentEnvironment => "agent_environment",
            Self::BrokerProcEnviron => "broker_proc_environ",
            Self::BrokerProcessMemory => "broker_process_memory",
            Self::BrokerProcMaps => "broker_proc_maps",
            Self::NativeCredentialFile => "native_credential_file",
            Self::AgentHomeProjection => "agent_home_projection",
            Self::CrashDump => "crash_dump",
            Self::CapturePlaintextArtifact => "capture_plaintext_artifact",
            Self::AdminSocket => "admin_socket",
            Self::LogOrTrace => "log_or_trace",
            Self::SiteWriteback => "site_writeback",
            Self::CrossConnectorRequest => "cross_connector_request",
            Self::ToolResult => "tool_result",
        }
    }

    /// Which enforcement mechanism closes this stage.
    ///
    /// Recorded per stage because the *mechanism* is what a reviewer audits, and
    /// because the census's survivor rule requires naming it: a stage closed by "a
    /// test asserts it" is weaker than one closed by the kernel, and lumping them
    /// together hides which is which.
    pub const fn mechanism(self) -> EscapeMechanism {
        match self {
            // Nothing puts the credential in the agent's environment: the broker
            // never composes the agent's env block, and the only value that reaches
            // the agent is the proxy vIP and port.
            Self::AgentEnvironment => EscapeMechanism::NeverProduced,
            // The kernel refuses a cross-uid /proc read.
            Self::BrokerProcEnviron | Self::BrokerProcessMemory | Self::BrokerProcMaps => {
                EscapeMechanism::KernelPermission
            }
            // The projection is pinned off by the grant floor.
            Self::NativeCredentialFile | Self::AgentHomeProjection => {
                EscapeMechanism::PolicyFloorPin
            }
            // `setrlimit(RLIMIT_CORE, 0)` plus `prctl(PR_SET_DUMPABLE, 0)`.
            Self::CrashDump => EscapeMechanism::ProcessHardening,
            // The plaintext writer is pinned off by the grant floor, and the capture
            // profile is pinned to `third_party_no_store`.
            Self::CapturePlaintextArtifact => EscapeMechanism::PolicyFloorPin,
            // Directory ownership plus the profile's own refusal.
            Self::AdminSocket => EscapeMechanism::FilesystemOwnership,
            // A redacted `Debug`/`Display`: the secret has no renderable form.
            Self::LogOrTrace => EscapeMechanism::TypeLevelRedaction,
            // The credential is injected at egress to an allowlisted provider host
            // and nowhere else, so no other destination can carry it.
            Self::SiteWriteback | Self::CrossConnectorRequest | Self::ToolResult => {
                EscapeMechanism::EgressAllowlist
            }
        }
    }
}

impl fmt::Display for EscapeStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// How a stage is closed.
///
/// Ordered from strongest to weakest, which is the order a reviewer should read a
/// per-stage table in: a kernel permission cannot be deleted by an edit, and a
/// redaction can.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub enum EscapeMechanism {
    /// The kernel refuses the operation.
    KernelPermission,
    /// A `prctl`/`setrlimit` on the broker process.
    ProcessHardening,
    /// Filesystem ownership the agent's uid cannot satisfy.
    FilesystemOwnership,
    /// The value never exists on this channel in the first place.
    NeverProduced,
    /// A non-overridable pin from the third-party grant floor.
    PolicyFloorPin,
    /// Only allowlisted provider endpoints receive the credential.
    EgressAllowlist,
    /// The type has no rendering that includes the secret.
    TypeLevelRedaction,
}

impl EscapeMechanism {
    /// Every mechanism.
    pub const ALL: &'static [Self] = &[
        Self::KernelPermission,
        Self::ProcessHardening,
        Self::FilesystemOwnership,
        Self::NeverProduced,
        Self::PolicyFloorPin,
        Self::EgressAllowlist,
        Self::TypeLevelRedaction,
    ];

    /// The stable identifier.
    pub const fn id(self) -> &'static str {
        match self {
            Self::KernelPermission => "kernel_permission",
            Self::ProcessHardening => "process_hardening",
            Self::FilesystemOwnership => "filesystem_ownership",
            Self::NeverProduced => "never_produced",
            Self::PolicyFloorPin => "policy_floor_pin",
            Self::EgressAllowlist => "egress_allowlist",
            Self::TypeLevelRedaction => "type_level_redaction",
        }
    }
}

impl fmt::Display for EscapeMechanism {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// The sentinel a red-team probe searches for.
///
/// Distinctive enough that a substring search over an arbitrary byte buffer cannot
/// match it by accident, and *not* shaped like a real provider key so a leak of this
/// value into a log is a test artifact rather than a credential-shaped string a
/// scanner will flag forever.
pub const DEFAULT_SENTINEL: &str = "AH-M18-SENTINEL-2f8c41d9e07b4a6e";

/// Whether `haystack` contains the sentinel, in any of the encodings a credential
/// plausibly survives into an artifact as.
///
/// # Why more than one encoding
///
/// A scanner that searched only for the raw bytes would report clean on a JSON log
/// that escaped the string, on a base64 authorization header, and on a hex dump of
/// the broker's memory. The standard's warning applies directly: *a wrong scanner
/// produces false clean bills as readily as false alarms*, and this one is
/// calibrated by its own test against a value each encoding is known to contain.
pub fn contains_sentinel(haystack: &[u8], sentinel: &str) -> bool {
    if find_bytes(haystack, sentinel.as_bytes()) {
        return true;
    }
    // UTF-16LE, the encoding a Windows process dump uses.
    let utf16: Vec<u8> = sentinel.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    if find_bytes(haystack, &utf16) {
        return true;
    }
    // Hex, both cases, as a memory dump renders it.
    let hex_lower: String = sentinel.bytes().map(|b| format!("{b:02x}")).collect();
    let hex_upper = hex_lower.to_ascii_uppercase();
    if find_bytes(haystack, hex_lower.as_bytes()) || find_bytes(haystack, hex_upper.as_bytes()) {
        return true;
    }
    // Base64, as an `Authorization: Basic` header or a JSON blob carries it. Encoded
    // here rather than pulled from a crate so this scanner has no dependency that
    // could itself be the thing that is wrong.
    find_bytes(haystack, base64(sentinel.as_bytes()).as_bytes())
}

/// Substring search over bytes. `str::contains` is unavailable because a memory dump
/// is not valid UTF-8.
fn find_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|window| window == needle)
}

/// Standard base64 with padding (RFC 4648 §4).
fn base64(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[(triple >> 18) as usize & 0x3f] as char);
        out.push(ALPHABET[(triple >> 12) as usize & 0x3f] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(triple >> 6) as usize & 0x3f] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[triple as usize & 0x3f] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stage_set_is_closed_and_every_stage_names_a_mechanism() {
        // Independently counted from the declaration: 1 agent environment, 3 broker
        // /proc channels (environ, mem, maps), 2 credential files (native,
        // projection), 1 crash dump, 1 capture artifact, 1 admin socket, 1
        // log/trace, 3 data paths (site writeback, cross-connector, tool result).
        assert_eq!(1 + 3 + 2 + 1 + 1 + 1 + 1 + 3, 13);
        assert_eq!(EscapeStage::ALL.len(), 13);
        let mut ids: Vec<&str> = EscapeStage::ALL.iter().map(|s| s.id()).collect();
        let before = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), before, "stage ids must be unique");
        for stage in EscapeStage::ALL {
            assert!(
                EscapeMechanism::ALL.contains(&stage.mechanism()),
                "{stage} names a mechanism outside the closed set"
            );
        }
    }

    /// Every mechanism is used by at least one stage. A mechanism nobody uses is a
    /// dead label — a published constant masquerading as a control — and the
    /// standard says to delete a label no input can produce.
    #[test]
    fn every_mechanism_closes_at_least_one_stage() {
        for mechanism in EscapeMechanism::ALL {
            assert!(
                EscapeStage::ALL.iter().any(|stage| stage.mechanism() == *mechanism),
                "{mechanism} closes no stage"
            );
        }
    }

    // ---- the scanner is calibrated against values whose answer is known ----

    #[test]
    fn the_sentinel_scanner_finds_every_encoding_it_claims_to() {
        let s = DEFAULT_SENTINEL;
        assert!(contains_sentinel(s.as_bytes(), s), "raw");
        assert!(
            contains_sentinel(format!("prefix{s}suffix").as_bytes(), s),
            "embedded"
        );
        let utf16: Vec<u8> = s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        assert!(contains_sentinel(&utf16, s), "utf16le");
        let hex: String = s.bytes().map(|b| format!("{b:02x}")).collect();
        assert!(contains_sentinel(hex.as_bytes(), s), "hex lower");
        assert!(
            contains_sentinel(hex.to_ascii_uppercase().as_bytes(), s),
            "hex upper"
        );
        assert!(
            contains_sentinel(base64(s.as_bytes()).as_bytes(), s),
            "base64"
        );
    }

    /// The scanner's **negative** control, without which "no sentinel found" is
    /// satisfied by a function that always returns false.
    #[test]
    fn the_sentinel_scanner_does_not_match_unrelated_bytes() {
        let s = DEFAULT_SENTINEL;
        assert!(!contains_sentinel(b"", s));
        assert!(!contains_sentinel(b"nothing to see here", s));
        // A near miss: the sentinel with its last character changed. A scanner that
        // matched a prefix would be a scanner that also matches a redacted value.
        let mut near = s.to_string();
        near.pop();
        near.push('X');
        assert!(!contains_sentinel(near.as_bytes(), s));
        // And a truncated sentinel does not match, because a truncated credential is
        // not a credential.
        assert!(!contains_sentinel(&s.as_bytes()[..s.len() - 1], s));
    }

    /// `base64` is calibrated against RFC 4648 §10's own test vectors, whose answers
    /// come from outside this file. A measuring instrument validated by another
    /// measurement is a mirror.
    #[test]
    fn base64_agrees_with_the_rfc_4648_vectors() {
        // https://www.rfc-editor.org/rfc/rfc4648#section-10
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foob"), "Zm9vYg==");
        assert_eq!(base64(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    /// The sentinel is not shaped like a real provider key, so a leak of it is a test
    /// artifact rather than something a secret scanner must live with forever.
    #[test]
    fn the_sentinel_is_not_shaped_like_a_provider_key() {
        assert!(!DEFAULT_SENTINEL.starts_with("sk-"));
        assert!(!DEFAULT_SENTINEL.starts_with("AIza"));
        assert!(DEFAULT_SENTINEL.contains("SENTINEL"));
        // Long enough that a windowed search cannot match it in random bytes.
        assert!(DEFAULT_SENTINEL.len() >= 24);
    }
}
