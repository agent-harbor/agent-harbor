// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fail-closed authorization and evidence for the legacy signed-context cutover.
//!
//! The evidence ledger is an observation, never an authorization oracle. A
//! separate operator-owned document supplies the exact release refs, evidence
//! digest, observation window, topology, process identities, artifact digests,
//! and required probes. Both documents use RFC 8785 canonical JSON and are
//! opened through one validated file handle before any database connection is
//! attempted.

#![cfg_attr(
    not(unix),
    allow(dead_code, unused_imports),
    doc = "On non-unix targets only the fail-closed stub is reachable."
)]
// Everything below the stub — the canonical-JSON validators, schema constants
// and digest helpers — exists to serve the unix implementation, which is the
// only one that can authorize (it needs `O_NOFOLLOW` plus the file's
// mode/uid/gid). On Windows `read_legacy_bridge_rollout` returns
// `RolloutLedgerUnsupportedPlatform` before reaching any of it, so the whole
// supporting cast is dead there. Said once here rather than annotating each
// item, and deliberately NOT `#[cfg(unix)]`-gated wholesale: the shared types
// stay compiled so `ah-migrate`'s public API has the same shape on every
// platform.

use std::collections::{BTreeMap, BTreeSet};
#[cfg(unix)]
use std::fs::OpenOptions;
use std::io::Read as _;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::Path;

use serde::de::{DeserializeSeed as _, Error as _, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::MigrationError;

const AUTHORIZATION_SCHEMA: &str = "agent-harbor.legacy-bridge-authorization.v1";
const EVIDENCE_SCHEMA: &str = "agent-harbor.legacy-bridge-evidence.v1";
// The bridge is a one-shot compatibility path for this independently audited
// pair, not a general mechanism for authorizing arbitrary commits. Keep the
// values in the validator (rather than trusting mutually consistent rollout
// documents) so an operator document cannot silently widen the admitted
// product/platform catalog.
const LEGACY_BRIDGE_PRODUCT_REF: &str = "61d73a7ae69438890930731ffc0bfa55bd196d15";
const LEGACY_BRIDGE_PLATFORM_REF: &str = "3536c2efdbb97a6530ec2e6a2b127303c17a6bd3";
const ACCESS_POINT_PRE_CUTOVER_PROBES: &[&str] =
    &["artifact-identity", "connect-existing", "health"];
const EXECUTOR_GATEWAY_PRE_CUTOVER_PROBES: &[&str] = &[
    "artifact-identity",
    "connect-existing",
    "health",
    "quic-authorized",
    "quic-cross-org-denied",
];
const MAX_DOCUMENT_BYTES: u64 = 1024 * 1024;
// RFC 8785 consumes the I-JSON number domain. The rollout schema intentionally
// permits only integers, so bounding them to the exactly interoperable IEEE-754
// range avoids accepting a decimal integer that another conforming JCS
// implementation would round while calculating the authorization digest.
const MAX_EXACT_JSON_INTEGER: u64 = (1_u64 << 53) - 1;

/// Exact, independently authorized rollout evidence accepted for a cutover.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedLegacyBridgeRollout {
    evidence_sha256: String,
}

impl ValidatedLegacyBridgeRollout {
    /// Digest of the RFC 8785 canonical evidence payload authorized by the
    /// operator. This value is safe to log; it contains no credentials.
    pub fn evidence_sha256(&self) -> &str {
        &self.evidence_sha256
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct AuthorizationEnvelope {
    schema: String,
    authorization: LegacyBridgeAuthorization,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct LegacyBridgeAuthorization {
    evidence_sha256: String,
    bridge_product_ref: String,
    bridge_platform_ref: String,
    observed_at_unix_seconds_min: u64,
    observed_at_unix_seconds_max: u64,
    processes: Vec<AuthorizedProcess>,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd)]
#[serde(deny_unknown_fields)]
struct AuthorizedProcess {
    node: String,
    role: LegacyBridgeRole,
    process_identity: String,
    artifact_sha256: String,
    required_probes: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct EvidenceEnvelope {
    schema: String,
    payload: LegacyBridgeEvidence,
    evidence_sha256: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct LegacyBridgeEvidence {
    observed_at_unix_seconds: u64,
    bridge_product_ref: String,
    bridge_platform_ref: String,
    unsigned_legacy_process_count: u64,
    processes: Vec<ObservedProcess>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct ObservedProcess {
    node: String,
    role: LegacyBridgeRole,
    process_identity: String,
    product_ref: String,
    platform_ref: String,
    artifact_sha256: String,
    probes: BTreeMap<String, bool>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd)]
#[serde(rename_all = "kebab-case")]
enum LegacyBridgeRole {
    AccessPoint,
    ExecutorGateway,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct ProcessKey {
    node: String,
    role: LegacyBridgeRole,
    process_identity: String,
}

impl From<&AuthorizedProcess> for ProcessKey {
    fn from(process: &AuthorizedProcess) -> Self {
        Self {
            node: process.node.clone(),
            role: process.role,
            process_identity: process.process_identity.clone(),
        }
    }
}

impl From<&ObservedProcess> for ProcessKey {
    fn from(process: &ObservedProcess) -> Self {
        Self {
            node: process.node.clone(),
            role: process.role,
            process_identity: process.process_identity.clone(),
        }
    }
}

/// Read and validate the independent operator authorization and rollout
/// evidence documents before the legacy signed-context migration starts.
/// Non-unix arm: fail CLOSED.
///
/// The unix implementation authorizes on POSIX file semantics — it opens each
/// document with `O_NOFOLLOW | O_CLOEXEC` and validates the file's mode, uid and
/// gid. Windows has no faithful equivalent, and this ledger is explicitly "an
/// observation, never an authorization oracle", so approximating those checks
/// with ACLs would weaken exactly the guarantee the module exists to provide.
/// The cutover ships as the NixOS module `nix/legacy-signed-context-bridge.nix`,
/// so there is no Windows deployment to serve.
#[cfg(not(unix))]
pub fn read_legacy_bridge_rollout(
    _authorization_path: &Path,
    _evidence_path: &Path,
) -> Result<ValidatedLegacyBridgeRollout, MigrationError> {
    Err(MigrationError::RolloutLedgerUnsupportedPlatform)
}

#[cfg(unix)]
pub fn read_legacy_bridge_rollout(
    authorization_path: &Path,
    evidence_path: &Path,
) -> Result<ValidatedLegacyBridgeRollout, MigrationError> {
    let (authorization_bytes, authorization_identity) =
        read_safe_document(authorization_path, "authorization")?;
    let (evidence_bytes, evidence_identity) = read_safe_document(evidence_path, "evidence")?;
    if authorization_identity == evidence_identity {
        return Err(MigrationError::AliasedRolloutDocuments);
    }

    let authorization_value = parse_unique_json(&authorization_bytes)
        .map_err(|_| MigrationError::InvalidRolloutAuthorization)?;
    require_canonical_document(&authorization_bytes, &authorization_value)
        .map_err(|_| MigrationError::InvalidRolloutAuthorization)?;
    let authorization: AuthorizationEnvelope = serde_json::from_value(authorization_value)
        .map_err(|_| MigrationError::InvalidRolloutAuthorization)?;

    let evidence_value =
        parse_unique_json(&evidence_bytes).map_err(|_| MigrationError::InvalidRolloutEvidence)?;
    require_canonical_document(&evidence_bytes, &evidence_value)
        .map_err(|_| MigrationError::InvalidRolloutEvidence)?;
    let evidence_payload_value = evidence_value
        .get("payload")
        .cloned()
        .ok_or(MigrationError::InvalidRolloutEvidence)?;
    let evidence: EvidenceEnvelope = serde_json::from_value(evidence_value)
        .map_err(|_| MigrationError::InvalidRolloutEvidence)?;

    validate_rollout(&authorization, &evidence, &evidence_payload_value)
}

fn validate_rollout(
    authorization: &AuthorizationEnvelope,
    evidence: &EvidenceEnvelope,
    evidence_payload_value: &Value,
) -> Result<ValidatedLegacyBridgeRollout, MigrationError> {
    if authorization.schema != AUTHORIZATION_SCHEMA
        || evidence.schema != EVIDENCE_SCHEMA
        || !exact_lower_hex(&authorization.authorization.evidence_sha256, 64)
        || authorization.authorization.bridge_product_ref != LEGACY_BRIDGE_PRODUCT_REF
        || authorization.authorization.bridge_platform_ref != LEGACY_BRIDGE_PLATFORM_REF
        || authorization.authorization.observed_at_unix_seconds_min
            > authorization.authorization.observed_at_unix_seconds_max
    {
        return Err(MigrationError::UnsafeRolloutEvidence);
    }

    let payload_bytes = canonical_json(evidence_payload_value)
        .map_err(|_| MigrationError::InvalidRolloutEvidence)?;
    let payload_digest = format!("{:x}", Sha256::digest(&payload_bytes));
    if !exact_lower_hex(&evidence.evidence_sha256, 64)
        || evidence.evidence_sha256 != payload_digest
        || authorization.authorization.evidence_sha256 != payload_digest
    {
        return Err(MigrationError::UnsafeRolloutEvidence);
    }

    let authorization = &authorization.authorization;
    let payload = &evidence.payload;
    if payload.unsigned_legacy_process_count != 0
        || payload.bridge_product_ref != authorization.bridge_product_ref
        || payload.bridge_platform_ref != authorization.bridge_platform_ref
        || payload.observed_at_unix_seconds < authorization.observed_at_unix_seconds_min
        || payload.observed_at_unix_seconds > authorization.observed_at_unix_seconds_max
        || authorization.processes.len() != 4
        || payload.processes.len() != 4
    {
        return Err(MigrationError::UnsafeRolloutEvidence);
    }

    let mut authorized = BTreeMap::new();
    let mut authorized_identities = BTreeSet::new();
    for process in &authorization.processes {
        let required_probes: BTreeSet<&str> =
            process.required_probes.iter().map(String::as_str).collect();
        if !safe_identifier(&process.node)
            || !safe_identifier(&process.process_identity)
            || !exact_lower_hex(&process.artifact_sha256, 64)
            || required_probes.len() != process.required_probes.len()
            || !required_probes.iter().all(|probe| safe_identifier(probe))
            || required_probes != exact_pre_cutover_probes(process.role)
            || !authorized_identities.insert(process.process_identity.as_str())
            || authorized.insert(ProcessKey::from(process), process).is_some()
        {
            return Err(MigrationError::UnsafeRolloutEvidence);
        }
    }
    if !exact_production_topology(authorized.keys()) {
        return Err(MigrationError::UnsafeRolloutEvidence);
    }

    let mut observed = BTreeSet::new();
    let mut observed_identities = BTreeSet::new();
    for process in &payload.processes {
        let key = ProcessKey::from(process);
        let Some(expected) = authorized.get(&key) else {
            return Err(MigrationError::UnsafeRolloutEvidence);
        };
        let observed_probes: BTreeSet<&str> = process.probes.keys().map(String::as_str).collect();
        let required_probes: BTreeSet<&str> =
            expected.required_probes.iter().map(String::as_str).collect();
        if !observed.insert(key)
            || !observed_identities.insert(process.process_identity.as_str())
            || process.product_ref != authorization.bridge_product_ref
            || process.platform_ref != authorization.bridge_platform_ref
            || process.artifact_sha256 != expected.artifact_sha256
            || observed_probes != required_probes
            || process.probes.values().any(|passed| !passed)
        {
            return Err(MigrationError::UnsafeRolloutEvidence);
        }
    }
    if observed.len() != authorized.len()
        || !authorized.keys().all(|expected| observed.contains(expected))
    {
        return Err(MigrationError::UnsafeRolloutEvidence);
    }

    Ok(ValidatedLegacyBridgeRollout {
        evidence_sha256: payload_digest,
    })
}

fn exact_production_topology<'a>(processes: impl Iterator<Item = &'a ProcessKey>) -> bool {
    let actual: BTreeSet<(&str, LegacyBridgeRole)> =
        processes.map(|process| (process.node.as_str(), process.role)).collect();
    let expected = BTreeSet::from([
        ("agent-harbor-prod-001", LegacyBridgeRole::AccessPoint),
        ("agent-harbor-prod-002", LegacyBridgeRole::AccessPoint),
        (
            "agent-harbor-prod-gateway-001",
            LegacyBridgeRole::ExecutorGateway,
        ),
        (
            "agent-harbor-prod-gateway-002",
            LegacyBridgeRole::ExecutorGateway,
        ),
    ]);
    actual == expected
}

/// The old fleet cannot prove the signed-context policy before that policy is
/// installed. Keep the admissible pre-cutover observations in the binary so an
/// authorization document cannot turn a circular, self-authorizing
/// `signed-org-context` claim into a migration prerequisite. The signed policy
/// probe is retained separately after commit by a restricted external database
/// client.
fn exact_pre_cutover_probes(role: LegacyBridgeRole) -> BTreeSet<&'static str> {
    match role {
        LegacyBridgeRole::AccessPoint => ACCESS_POINT_PRE_CUTOVER_PROBES,
        LegacyBridgeRole::ExecutorGateway => EXECUTOR_GATEWAY_PRE_CUTOVER_PROBES,
    }
    .iter()
    .copied()
    .collect()
}

fn exact_lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn safe_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':' | b'@' | b'/')
        })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FileIdentity {
    device: u64,
    inode: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FileSecuritySnapshot {
    identity: FileIdentity,
    length: u64,
    mode: u32,
    owner: u32,
    group: u32,
    links: u64,
    modified_seconds: i64,
    modified_nanoseconds: i64,
    changed_seconds: i64,
    changed_nanoseconds: i64,
}

#[cfg(unix)]
impl From<&std::fs::Metadata> for FileSecuritySnapshot {
    fn from(metadata: &std::fs::Metadata) -> Self {
        Self {
            identity: FileIdentity {
                device: metadata.dev(),
                inode: metadata.ino(),
            },
            length: metadata.len(),
            mode: metadata.mode(),
            owner: metadata.uid(),
            group: metadata.gid(),
            links: metadata.nlink(),
            modified_seconds: metadata.mtime(),
            modified_nanoseconds: metadata.mtime_nsec(),
            changed_seconds: metadata.ctime(),
            changed_nanoseconds: metadata.ctime_nsec(),
        }
    }
}

#[cfg(unix)]
fn read_safe_document(
    path: &Path,
    plane: &'static str,
) -> Result<(Vec<u8>, FileIdentity), MigrationError> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|_| MigrationError::UnsafeRolloutFile { plane })?;
    let before_metadata =
        file.metadata().map_err(|_| MigrationError::UnsafeRolloutFile { plane })?;
    validate_metadata(&before_metadata, plane)?;
    let before = FileSecuritySnapshot::from(&before_metadata);

    let mut bytes = Vec::with_capacity(before.length as usize);
    (&mut file)
        .take(MAX_DOCUMENT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| MigrationError::UnsafeRolloutFile { plane })?;
    let after_metadata =
        file.metadata().map_err(|_| MigrationError::UnsafeRolloutFile { plane })?;
    validate_metadata(&after_metadata, plane)?;
    let after = FileSecuritySnapshot::from(&after_metadata);
    if bytes.is_empty()
        || bytes.len() as u64 > MAX_DOCUMENT_BYTES
        || before != after
        || bytes.len() as u64 != before.length
    {
        return Err(MigrationError::UnsafeRolloutFile { plane });
    }
    Ok((bytes, before.identity))
}

#[cfg(unix)]
fn validate_metadata(
    metadata: &std::fs::Metadata,
    plane: &'static str,
) -> Result<(), MigrationError> {
    let mode = metadata.mode() & 0o7777;
    // Systemd credential files are commonly 0400, while operator-managed
    // read-only projections may be 0440 or 0444. Owner-writable 0600/0640/0644
    // files are also safe when the trusted owner is root or this process. Group
    // or other write, any executable bit, special file types, and hard links
    // are rejected.
    if !metadata.file_type().is_file()
        || metadata.len() == 0
        || metadata.len() > MAX_DOCUMENT_BYTES
        || metadata.nlink() != 1
        || !owner_is_safe(metadata.uid(), unsafe { libc::geteuid() })
        || mode & 0o111 != 0
        || mode & 0o022 != 0
        || mode & 0o400 == 0
    {
        return Err(MigrationError::UnsafeRolloutFile { plane });
    }
    Ok(())
}

#[cfg(unix)]
fn owner_is_safe(owner: u32, effective_uid: u32) -> bool {
    owner == 0 || owner == effective_uid
}

fn require_canonical_document(bytes: &[u8], value: &Value) -> Result<(), ()> {
    let canonical = canonical_json(value)?;
    if bytes == canonical { Ok(()) } else { Err(()) }
}

// The rollout schema deliberately permits only exactly interoperable I-JSON
// integers and ASCII strings. Under those constraints this is RFC 8785
// serialization: object keys are UTF-16 ordered, strings use JSON escaping, and
// integers use their shortest decimal representation. Rejecting floats avoids
// IEEE-754 re-encoding ambiguity in a security gate that has no need for
// fractional values.
fn canonical_json(value: &Value) -> Result<Vec<u8>, ()> {
    fn write(value: &Value, output: &mut Vec<u8>) -> Result<(), ()> {
        match value {
            Value::Null => output.extend_from_slice(b"null"),
            Value::Bool(true) => output.extend_from_slice(b"true"),
            Value::Bool(false) => output.extend_from_slice(b"false"),
            Value::Number(number)
                if number
                    .as_i64()
                    .is_some_and(|value| value.unsigned_abs() <= MAX_EXACT_JSON_INTEGER)
                    || number.as_u64().is_some_and(|value| value <= MAX_EXACT_JSON_INTEGER) =>
            {
                output.extend_from_slice(number.to_string().as_bytes());
            }
            Value::Number(_) => return Err(()),
            Value::String(string) => {
                if !string.is_ascii() {
                    return Err(());
                }
                serde_json::to_writer(output, string).map_err(|_| ())?;
            }
            Value::Array(values) => {
                output.push(b'[');
                for (index, value) in values.iter().enumerate() {
                    if index > 0 {
                        output.push(b',');
                    }
                    write(value, output)?;
                }
                output.push(b']');
            }
            Value::Object(object) => {
                let mut entries: Vec<_> = object.iter().collect();
                entries
                    .sort_by(|(left, _), (right, _)| left.encode_utf16().cmp(right.encode_utf16()));
                output.push(b'{');
                for (index, (key, value)) in entries.into_iter().enumerate() {
                    if index > 0 {
                        output.push(b',');
                    }
                    serde_json::to_writer(&mut *output, key).map_err(|_| ())?;
                    output.push(b':');
                    write(value, output)?;
                }
                output.push(b'}');
            }
        }
        Ok(())
    }

    let mut output = Vec::new();
    write(value, &mut output)?;
    Ok(output)
}

struct UniqueValueSeed;

impl<'de> serde::de::DeserializeSeed<'de> for UniqueValueSeed {
    type Value = Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(UniqueValueVisitor)
    }
}

struct UniqueValueVisitor;

impl<'de> Visitor<'de> for UniqueValueVisitor {
    type Value = Value;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("JSON without duplicate object keys or floating-point numbers")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        if value.unsigned_abs() > MAX_EXACT_JSON_INTEGER {
            return Err(E::custom("integer exceeds the exact I-JSON range"));
        }
        Ok(Value::Number(value.into()))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        if value > MAX_EXACT_JSON_INTEGER {
            return Err(E::custom("integer exceeds the exact I-JSON range"));
        }
        Ok(Value::Number(value.into()))
    }

    fn visit_f64<E>(self, _value: f64) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        Err(E::custom("floating-point values are forbidden"))
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        Ok(Value::String(value.to_string()))
    }

    fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
        Ok(Value::String(value))
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut values = Vec::new();
        while let Some(value) = sequence.next_element_seed(UniqueValueSeed)? {
            values.push(value);
        }
        Ok(Value::Array(values))
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut object = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if object.contains_key(&key) {
                return Err(A::Error::custom("duplicate JSON object key"));
            }
            object.insert(key, map.next_value_seed(UniqueValueSeed)?);
        }
        Ok(Value::Object(object))
    }
}

fn parse_unique_json(bytes: &[u8]) -> Result<Value, serde_json::Error> {
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let value = UniqueValueSeed.deserialize(&mut deserializer)?;
    deserializer.end()?;
    Ok(value)
}

// The suite drives `symlink`, `PermissionsExt` and uid/gid checks — the very
// POSIX semantics the unix implementation authorizes on — so it belongs with
// that implementation rather than asserting something weaker elsewhere.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::fs::File;
    use std::io::Write as _;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    const PRODUCT_REF: &str = "61d73a7ae69438890930731ffc0bfa55bd196d15";
    const PLATFORM_REF: &str = "3536c2efdbb97a6530ec2e6a2b127303c17a6bd3";

    struct TestLog {
        path: std::path::PathBuf,
        file: File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let directory = std::env::temp_dir().join("ah-migrate-test-logs");
            fs::create_dir_all(&directory).expect("create test log directory");
            let path = directory.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
            let mut file = File::create(&path).expect("create unique test log");
            writeln!(file, "test={name}\nlog={}", path.display()).expect("initialize test log");
            Self { path, file }
        }

        fn record(&mut self, message: &str) {
            writeln!(self.file, "{message}").expect("write test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
                let mut stderr = std::io::stderr().lock();
                let _ = writeln!(stderr, "test log: {} ({size} bytes)", self.path.display());
            }
        }
    }

    fn processes() -> Vec<Value> {
        vec![
            process(
                "agent-harbor-prod-001",
                "access-point",
                "access-point-001@61d73",
                '1',
                &["artifact-identity", "connect-existing", "health"],
            ),
            process(
                "agent-harbor-prod-002",
                "access-point",
                "access-point-002@61d73",
                '2',
                &["artifact-identity", "connect-existing", "health"],
            ),
            process(
                "agent-harbor-prod-gateway-001",
                "executor-gateway",
                "executor-gateway-001@61d73",
                '3',
                &[
                    "artifact-identity",
                    "connect-existing",
                    "health",
                    "quic-authorized",
                    "quic-cross-org-denied",
                ],
            ),
            process(
                "agent-harbor-prod-gateway-002",
                "executor-gateway",
                "executor-gateway-002@61d73",
                '4',
                &[
                    "artifact-identity",
                    "connect-existing",
                    "health",
                    "quic-authorized",
                    "quic-cross-org-denied",
                ],
            ),
        ]
    }

    fn process(node: &str, role: &str, identity: &str, digest: char, probes: &[&str]) -> Value {
        serde_json::json!({
            "artifact_sha256": digest.to_string().repeat(64),
            "node": node,
            "platform_ref": PLATFORM_REF,
            "probes": probes.iter().map(|probe| ((*probe).to_string(), true)).collect::<BTreeMap<_, _>>(),
            "process_identity": identity,
            "product_ref": PRODUCT_REF,
            "role": role
        })
    }

    fn documents() -> (Value, Value) {
        let observed = processes();
        let authorized: Vec<Value> = observed
            .iter()
            .map(|process| {
                serde_json::json!({
                    "artifact_sha256": process["artifact_sha256"],
                    "node": process["node"],
                    "process_identity": process["process_identity"],
                    "required_probes": process["probes"].as_object().unwrap().keys().collect::<Vec<_>>(),
                    "role": process["role"]
                })
            })
            .collect();
        let authorization = serde_json::json!({
            "authorization": {
                "bridge_platform_ref": PLATFORM_REF,
                "bridge_product_ref": PRODUCT_REF,
                "evidence_sha256": "0".repeat(64),
                "observed_at_unix_seconds_max": 200,
                "observed_at_unix_seconds_min": 50,
                "processes": authorized
            },
            "schema": AUTHORIZATION_SCHEMA
        });
        let evidence = serde_json::json!({
            "evidence_sha256": "0".repeat(64),
            "payload": {
                "bridge_platform_ref": PLATFORM_REF,
                "bridge_product_ref": PRODUCT_REF,
                "observed_at_unix_seconds": 100,
                "processes": observed,
                "unsigned_legacy_process_count": 0
            },
            "schema": EVIDENCE_SCHEMA
        });
        seal(authorization, evidence)
    }

    fn seal(mut authorization: Value, mut evidence: Value) -> (Value, Value) {
        let payload = canonical_json(&evidence["payload"]).expect("canonical payload");
        let digest = format!("{:x}", Sha256::digest(payload));
        authorization["authorization"]["evidence_sha256"] = Value::String(digest.clone());
        evidence["evidence_sha256"] = Value::String(digest);
        (authorization, evidence)
    }

    fn write_documents(
        directory: &tempfile::TempDir,
        authorization: &Value,
        evidence: &Value,
    ) -> (std::path::PathBuf, std::path::PathBuf) {
        let authorization_path = directory.path().join("authorization.json");
        let evidence_path = directory.path().join("evidence.json");
        fs::write(
            &authorization_path,
            canonical_json(authorization).expect("canonical authorization"),
        )
        .expect("write authorization");
        fs::write(
            &evidence_path,
            canonical_json(evidence).expect("canonical evidence"),
        )
        .expect("write evidence");
        fs::set_permissions(&authorization_path, fs::Permissions::from_mode(0o400))
            .expect("protect authorization");
        fs::set_permissions(&evidence_path, fs::Permissions::from_mode(0o400))
            .expect("protect evidence");
        (authorization_path, evidence_path)
    }

    fn assert_refused(authorization: Value, evidence: Value) {
        let directory = tempfile::tempdir().expect("tempdir");
        let (authorization_path, evidence_path) =
            write_documents(&directory, &authorization, &evidence);
        assert!(
            read_legacy_bridge_rollout(&authorization_path, &evidence_path).is_err(),
            "hostile rollout documents were accepted"
        );
    }

    fn assert_raw_refused(authorization: &[u8], evidence: &[u8]) {
        let directory = tempfile::tempdir().expect("tempdir");
        let authorization_path = directory.path().join("authorization.json");
        let evidence_path = directory.path().join("evidence.json");
        fs::write(&authorization_path, authorization).expect("write raw authorization");
        fs::write(&evidence_path, evidence).expect("write raw evidence");
        fs::set_permissions(&authorization_path, fs::Permissions::from_mode(0o400))
            .expect("protect raw authorization");
        fs::set_permissions(&evidence_path, fs::Permissions::from_mode(0o400))
            .expect("protect raw evidence");
        assert!(
            read_legacy_bridge_rollout(&authorization_path, &evidence_path).is_err(),
            "hostile raw rollout documents were accepted"
        );
    }

    #[test]
    fn rollout_ledger_accepts_exact_authorized_production_topology_and_systemd_modes() {
        let mut log = TestLog::new(
            "rollout_ledger_accepts_exact_authorized_production_topology_and_systemd_modes",
        );
        let (authorization, evidence) = documents();
        for mode in [0o400, 0o440, 0o444, 0o600, 0o640, 0o644] {
            let directory = tempfile::tempdir().expect("tempdir");
            let (authorization_path, evidence_path) =
                write_documents(&directory, &authorization, &evidence);
            fs::set_permissions(&authorization_path, fs::Permissions::from_mode(mode))
                .expect("set authorization mode");
            fs::set_permissions(&evidence_path, fs::Permissions::from_mode(mode))
                .expect("set evidence mode");
            let validated = read_legacy_bridge_rollout(&authorization_path, &evidence_path)
                .expect("accept exact operator-authorized rollout");
            assert_eq!(
                validated.evidence_sha256(),
                evidence["evidence_sha256"].as_str().unwrap()
            );
        }
        log.record("all safe root/euid-owned systemd-compatible modes accepted");
    }

    #[test]
    fn rollout_ledger_rejects_missing_duplicate_unexpected_and_nonunique_processes() {
        let mut log = TestLog::new(
            "rollout_ledger_rejects_missing_duplicate_unexpected_and_nonunique_processes",
        );
        let (authorization, mut evidence) = documents();
        evidence["payload"]["processes"].as_array_mut().unwrap().pop();
        let (auth, evidence) = seal(authorization.clone(), evidence);
        assert_refused(auth, evidence);

        let (_, mut duplicate) = documents();
        let repeated = duplicate["payload"]["processes"][0].clone();
        duplicate["payload"]["processes"][1] = repeated;
        let (auth, duplicate) = seal(authorization.clone(), duplicate);
        assert_refused(auth, duplicate);

        let (_, mut unexpected) = documents();
        unexpected["payload"]["processes"][0]["node"] =
            Value::String("agent-harbor-prod-003".into());
        let (auth, unexpected) = seal(authorization.clone(), unexpected);
        assert_refused(auth, unexpected);

        let (_, mut identity) = documents();
        identity["payload"]["processes"][1]["process_identity"] =
            identity["payload"]["processes"][0]["process_identity"].clone();
        let (auth, identity) = seal(authorization, identity);
        assert_refused(auth, identity);
        log.record("missing, duplicate, unexpected, and nonunique identities refused");
    }

    #[test]
    fn rollout_ledger_rejects_duplicate_keys_noncanonical_bytes_and_hash_mutations() {
        let mut log = TestLog::new(
            "rollout_ledger_rejects_duplicate_keys_noncanonical_bytes_and_hash_mutations",
        );
        let (authorization, evidence) = documents();
        let canonical_authorization =
            canonical_json(&authorization).expect("canonical authorization bytes");
        let canonical_evidence = canonical_json(&evidence).expect("canonical evidence bytes");
        let authorization_text = String::from_utf8(canonical_authorization.clone()).unwrap();
        let evidence_text = String::from_utf8(canonical_evidence.clone()).unwrap();

        // Exercise duplicate rejection at every object depth in both document
        // types: envelope, authorization/payload, process, and probe map.
        for duplicate in [
            authorization_text.replacen(
                "\"schema\":\"agent-harbor.legacy-bridge-authorization.v1\"",
                "\"schema\":\"agent-harbor.legacy-bridge-authorization.v1\",\"schema\":\"agent-harbor.legacy-bridge-authorization.v1\"",
                1,
            ),
            authorization_text.replacen(
                "\"bridge_platform_ref\":",
                &format!("\"bridge_platform_ref\":\"{PLATFORM_REF}\",\"bridge_platform_ref\":"),
                1,
            ),
            authorization_text.replacen(
                &format!("\"artifact_sha256\":\"{}\"", "1".repeat(64)),
                &format!(
                    "\"artifact_sha256\":\"{0}\",\"artifact_sha256\":\"{0}\"",
                    "1".repeat(64)
                ),
                1,
            ),
        ] {
            assert_raw_refused(duplicate.as_bytes(), &canonical_evidence);
        }
        for duplicate in [
            evidence_text.replacen(
                "\"schema\":\"agent-harbor.legacy-bridge-evidence.v1\"",
                "\"schema\":\"agent-harbor.legacy-bridge-evidence.v1\",\"schema\":\"agent-harbor.legacy-bridge-evidence.v1\"",
                1,
            ),
            evidence_text.replacen(
                "\"bridge_platform_ref\":",
                &format!("\"bridge_platform_ref\":\"{PLATFORM_REF}\",\"bridge_platform_ref\":"),
                1,
            ),
            evidence_text.replacen(
                &format!("\"artifact_sha256\":\"{}\"", "1".repeat(64)),
                &format!(
                    "\"artifact_sha256\":\"{0}\",\"artifact_sha256\":\"{0}\"",
                    "1".repeat(64)
                ),
                1,
            ),
            evidence_text.replacen("\"health\":true", "\"health\":true,\"health\":true", 1),
        ] {
            assert_raw_refused(&canonical_authorization, duplicate.as_bytes());
        }

        for noncanonical in [
            format!("{}\n", authorization_text),
            authorization_text.replacen("\"schema\"", "\"\\u0073chema\"", 1),
        ] {
            assert_raw_refused(noncanonical.as_bytes(), &canonical_evidence);
        }
        for noncanonical in [
            format!("{}\n", evidence_text),
            evidence_text.replacen("\"schema\"", "\"\\u0073chema\"", 1),
            evidence_text.replacen(
                "\"observed_at_unix_seconds\":100",
                "\"observed_at_unix_seconds\":1e2",
                1,
            ),
            evidence_text.replacen(
                "\"observed_at_unix_seconds\":100",
                "\"observed_at_unix_seconds\":9007199254740992",
                1,
            ),
        ] {
            assert_raw_refused(&canonical_authorization, noncanonical.as_bytes());
        }

        let mut mutated = evidence;
        mutated["payload"]["observed_at_unix_seconds"] = Value::from(101_u64);
        assert_raw_refused(&canonical_authorization, &canonical_json(&mutated).unwrap());
        log.record("duplicate key, noncanonical bytes, and unbound mutation refused");
    }

    #[test]
    fn rollout_ledger_rejects_self_authorized_refs_topology_staleness_and_probe_failures() {
        let mut log = TestLog::new(
            "rollout_ledger_rejects_self_authorized_refs_topology_staleness_and_probe_failures",
        );
        let (authorization, _) = documents();
        for mutation in [
            "product-ref",
            "platform-ref",
            "stale",
            "legacy",
            "false-probe",
            "missing-probe",
            "circular-signed-context-probe",
        ] {
            let (_, mut evidence) = documents();
            match mutation {
                "product-ref" => {
                    evidence["payload"]["bridge_product_ref"] = Value::String("a".repeat(40));
                    evidence["payload"]["processes"][0]["product_ref"] =
                        Value::String("a".repeat(40));
                }
                "platform-ref" => {
                    evidence["payload"]["bridge_platform_ref"] = Value::String("b".repeat(40));
                    evidence["payload"]["processes"][0]["platform_ref"] =
                        Value::String("b".repeat(40));
                }
                "stale" => evidence["payload"]["observed_at_unix_seconds"] = Value::from(49_u64),
                "legacy" => {
                    evidence["payload"]["unsigned_legacy_process_count"] = Value::from(1_u64)
                }
                "false-probe" => {
                    evidence["payload"]["processes"][0]["probes"]["health"] = Value::Bool(false)
                }
                "missing-probe" => {
                    evidence["payload"]["processes"][0]["probes"]
                        .as_object_mut()
                        .unwrap()
                        .remove("health");
                }
                "circular-signed-context-probe" => {
                    evidence["payload"]["processes"][0]["probes"]["signed-org-context"] =
                        Value::Bool(true);
                }
                _ => unreachable!(),
            }
            // Authorize the mutated payload digest while retaining independent
            // expected refs/topology/probes. The semantic check must still fail;
            // a digest match cannot turn observations into authorization.
            let (authorization, evidence) = seal(authorization.clone(), evidence);
            assert_refused(authorization, evidence);
        }

        let (mut authorization, mut evidence) = documents();
        authorization["authorization"]["processes"][0]["required_probes"]
            .as_array_mut()
            .unwrap()
            .push(Value::String("signed-org-context".to_string()));
        evidence["payload"]["processes"][0]["probes"]["signed-org-context"] = Value::Bool(true);
        let (authorization, evidence) = seal(authorization, evidence);
        assert_refused(authorization, evidence);

        log.record(
            "self-asserted authority, stale evidence, legacy count, circular signed-context, and probes refused",
        );
    }

    #[test]
    fn rollout_ledger_rejects_self_consistent_non_bridge_release_refs() {
        let mut log =
            TestLog::new("rollout_ledger_rejects_self_consistent_non_bridge_release_refs");

        for target in ["product", "platform"] {
            let (mut authorization, mut evidence) = documents();
            let different_ref = match target {
                "product" => "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "platform" => "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                _ => unreachable!(),
            };

            authorization["authorization"][format!("bridge_{target}_ref")] =
                Value::String(different_ref.to_owned());
            evidence["payload"][format!("bridge_{target}_ref")] =
                Value::String(different_ref.to_owned());
            for process in evidence["payload"]["processes"].as_array_mut().expect("process array") {
                process[format!("{target}_ref")] = Value::String(different_ref.to_owned());
            }

            // The authorization and evidence agree, every process agrees, and
            // the evidence digest is freshly authorized. Only the binary's
            // immutable bridge-pair binding can reject these valid SHA-1-shaped
            // but unaudited refs.
            let (authorization, evidence) = seal(authorization, evidence);
            assert_refused(authorization, evidence);
            log.record(&format!("self-consistent non-bridge {target} ref refused"));
        }
    }

    #[test]
    fn rollout_ledger_rejects_symlink_permissions_size_hardlink_and_unsafe_owner_model() {
        let mut log = TestLog::new(
            "rollout_ledger_rejects_symlink_permissions_size_hardlink_and_unsafe_owner_model",
        );
        let (authorization, evidence) = documents();
        let directory = tempfile::tempdir().expect("tempdir");
        let (authorization_path, evidence_path) =
            write_documents(&directory, &authorization, &evidence);

        assert!(read_legacy_bridge_rollout(&authorization_path, &authorization_path).is_err());
        assert!(read_legacy_bridge_rollout(&authorization_path, directory.path()).is_err());
        assert!(read_legacy_bridge_rollout(&authorization_path, Path::new("/dev/null")).is_err());

        let link = directory.path().join("evidence-link.json");
        symlink(&evidence_path, &link).expect("create evidence symlink");
        assert!(read_legacy_bridge_rollout(&authorization_path, &link).is_err());

        fs::set_permissions(&evidence_path, fs::Permissions::from_mode(0o660))
            .expect("make evidence group writable");
        assert!(read_legacy_bridge_rollout(&authorization_path, &evidence_path).is_err());
        fs::set_permissions(&evidence_path, fs::Permissions::from_mode(0o400))
            .expect("restore evidence mode");

        for mode in [0o000, 0o200, 0o420, 0o402, 0o500, 0o700] {
            fs::set_permissions(&evidence_path, fs::Permissions::from_mode(mode))
                .expect("set hostile evidence mode");
            assert!(read_legacy_bridge_rollout(&authorization_path, &evidence_path).is_err());
        }
        fs::set_permissions(&evidence_path, fs::Permissions::from_mode(0o400))
            .expect("restore evidence mode after hostile matrix");

        let before = FileSecuritySnapshot::from(
            &fs::metadata(&evidence_path).expect("metadata before safe-mode transition"),
        );
        fs::set_permissions(&evidence_path, fs::Permissions::from_mode(0o600))
            .expect("change evidence mode");
        let after = FileSecuritySnapshot::from(
            &fs::metadata(&evidence_path).expect("metadata after safe-mode transition"),
        );
        assert_ne!(
            before, after,
            "same-handle metadata stability must notice even safe-to-safe changes"
        );
        fs::set_permissions(&evidence_path, fs::Permissions::from_mode(0o400))
            .expect("restore evidence after metadata transition");

        let hardlink = directory.path().join("evidence-hardlink.json");
        fs::hard_link(&evidence_path, &hardlink).expect("create evidence hard link");
        assert!(read_legacy_bridge_rollout(&authorization_path, &evidence_path).is_err());
        fs::remove_file(hardlink).expect("remove hard link");

        fs::set_permissions(&evidence_path, fs::Permissions::from_mode(0o600))
            .expect("make fixture writable for empty case");
        fs::write(&evidence_path, []).expect("write empty evidence");
        fs::set_permissions(&evidence_path, fs::Permissions::from_mode(0o400))
            .expect("protect empty fixture");
        assert!(read_legacy_bridge_rollout(&authorization_path, &evidence_path).is_err());

        let oversized = vec![b'x'; (MAX_DOCUMENT_BYTES + 1) as usize];
        fs::set_permissions(&evidence_path, fs::Permissions::from_mode(0o600))
            .expect("make fixture writable");
        fs::write(&evidence_path, oversized).expect("write oversized evidence");
        fs::set_permissions(&evidence_path, fs::Permissions::from_mode(0o400))
            .expect("protect oversized fixture");
        assert!(read_legacy_bridge_rollout(&authorization_path, &evidence_path).is_err());

        // Ownership validation is exercised without requiring privileged chown
        // in the test process: only root or the effective uid is accepted.
        let effective = unsafe { libc::geteuid() };
        assert!(owner_is_safe(0, effective));
        assert!(owner_is_safe(effective, effective));
        let hostile = if effective == u32::MAX {
            effective - 1
        } else {
            effective + 1
        };
        assert!(!owner_is_safe(hostile, effective));
        log.record("symlink, writable, hardlink, oversized, and hostile owner refused");
    }
}
