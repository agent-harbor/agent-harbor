// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Multi-OS fleet domain types for follower selection, fencing metadata, and
//! run-everywhere aggregation.
//!
//! These types follow the behavior outlined in `specs/Public/Multi-OS-Testing.md`
//! and are shared across CLI, REST, and harness layers. They are intentionally
//! serde-friendly and carry validation helpers so that config and API payloads
//! can be validated consistently before execution.

use chrono::{DateTime, Utc};
use once_cell::sync::Lazy;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::Path;
use validator::{Validate, ValidationError};

#[cfg(feature = "ssz")]
use ssz_derive::{Decode as SszDecode, Encode as SszEncode};

static FILESET_NAME_RE: Lazy<regex::Regex> =
    Lazy::new(|| regex::Regex::new(r"^[A-Za-z0-9_-]+$").expect("valid regex"));

/// Supported operating systems for fleet members.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum OperatingSystem {
    Linux,
    Macos,
    Windows,
}

/// Transport preference for leader → follower execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[serde(rename_all = "lowercase")]
pub enum TransportMethod {
    /// Direct TCP connection when reachable and allowed.
    Direct,
    /// HTTP CONNECT via access point.
    Connect,
    /// Client-side relay (multi-hop) when peers are isolated.
    Relay,
}

#[cfg(feature = "ssz")]
fn to_os_code(os: OperatingSystem) -> u8 {
    match os {
        OperatingSystem::Linux => 0,
        OperatingSystem::Macos => 1,
        OperatingSystem::Windows => 2,
    }
}

#[cfg(feature = "ssz")]
fn from_os_code(code: u8) -> Option<OperatingSystem> {
    match code {
        0 => Some(OperatingSystem::Linux),
        1 => Some(OperatingSystem::Macos),
        2 => Some(OperatingSystem::Windows),
        _ => None,
    }
}

#[cfg(feature = "ssz")]
fn to_transport_code(t: TransportMethod) -> u8 {
    match t {
        TransportMethod::Direct => 0,
        TransportMethod::Connect => 1,
        TransportMethod::Relay => 2,
    }
}

#[cfg(feature = "ssz")]
fn from_transport_code(code: u8) -> Option<TransportMethod> {
    match code {
        0 => Some(TransportMethod::Direct),
        1 => Some(TransportMethod::Connect),
        2 => Some(TransportMethod::Relay),
        _ => None,
    }
}

impl TransportMethod {
    /// Default preference order: prefer direct paths, then CONNECT, then relay.
    pub fn preference_order() -> Vec<Self> {
        vec![Self::Direct, Self::Connect, Self::Relay]
    }
}

/// Simple key/value tag attached to fleet members and selectors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "kebab-case")]
pub struct Tag {
    #[validate(custom(function = "validate_tag_component"))]
    pub key: String,
    #[validate(custom(function = "validate_tag_component"))]
    pub value: String,
}

fn validate_tag_component(value: &str) -> Result<(), ValidationError> {
    if value.trim().is_empty() {
        return Err(ValidationError::new("empty_tag"));
    }
    if value.chars().any(char::is_whitespace) {
        let mut err = ValidationError::new("tag_whitespace");
        err.add_param("value".into(), &value.to_string());
        return Err(err);
    }
    Ok(())
}

/// Fleet member descriptor used for selection and reporting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "kebab-case")]
pub struct FleetHost {
    #[validate(length(min = 1, message = "host name is required"))]
    pub name: String,
    pub os: OperatingSystem,
    #[serde(default)]
    #[validate(nested)]
    pub tags: Vec<Tag>,
    /// Available transports ordered by preference for this host.
    #[serde(default = "TransportMethod::preference_order")]
    pub transports: Vec<TransportMethod>,
    /// Local workspace directory for this follower (used in local execution mode).
    ///
    /// When set, `execute_real_on_host` will `cd` into this directory before
    /// running commands. In production, the workspace lives on the remote host
    /// and is synced via Mutagen; this field simulates that for local testing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_dir: Option<std::path::PathBuf>,
}

/// Host reference used inside results and fence metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "kebab-case")]
pub struct HostRef {
    #[validate(length(min = 1, message = "host name is required"))]
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os: Option<OperatingSystem>,
}

/// Selector set for run-everywhere operations.
///
/// Explicit host names take precedence over tag filters; tags are consulted only
/// when no hosts are specified. Setting `all=true` selects every host when
/// neither hosts nor tags are provided.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "kebab-case")]
pub struct TargetSelector {
    #[serde(default)]
    #[validate(custom(function = "validate_host_list"))]
    pub hosts: Vec<String>,
    #[serde(default)]
    #[validate(nested)]
    pub tags: Vec<Tag>,
    #[serde(default)]
    pub all: bool,
}

impl TargetSelector {
    /// Return the subset of fleet hosts that match this selector, applying
    /// host-name precedence over tags.
    pub fn select<'a>(&self, hosts: &'a [FleetHost]) -> Vec<&'a FleetHost> {
        if !self.hosts.is_empty() {
            let wanted: std::collections::HashSet<&str> =
                self.hosts.iter().map(String::as_str).collect();
            return hosts.iter().filter(|h| wanted.contains(h.name.as_str())).collect();
        }

        if !self.tags.is_empty() {
            return hosts.iter().filter(|h| tags_match(&self.tags, &h.tags)).collect();
        }

        if self.all {
            return hosts.iter().collect();
        }

        Vec::new()
    }
}

fn tags_match(needle: &[Tag], haystack: &[Tag]) -> bool {
    needle.iter().all(|t| haystack.iter().any(|h| h == t))
}

fn validate_host_list(hosts: &Vec<String>) -> Result<(), ValidationError> {
    for host in hosts {
        if host.trim().is_empty() {
            return Err(ValidationError::new("empty_host"));
        }
    }
    Ok(())
}

/// Fence lifecycle states emitted by the leader.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum FenceState {
    Pending,
    InProgress,
    Completed,
    Failed,
    Timeout,
}

#[cfg(feature = "ssz")]
fn to_fence_state_code(state: FenceState) -> u8 {
    match state {
        FenceState::Pending => 0,
        FenceState::InProgress => 1,
        FenceState::Completed => 2,
        FenceState::Failed => 3,
        FenceState::Timeout => 4,
    }
}

#[cfg(feature = "ssz")]
fn from_fence_state_code(code: u8) -> Option<FenceState> {
    match code {
        0 => Some(FenceState::Pending),
        1 => Some(FenceState::InProgress),
        2 => Some(FenceState::Completed),
        3 => Some(FenceState::Failed),
        4 => Some(FenceState::Timeout),
        _ => None,
    }
}

/// Session metadata shared across run-everywhere envelopes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "kebab-case")]
pub struct SessionMetadata {
    #[validate(length(min = 1))]
    pub id: String,
    #[validate(length(min = 1))]
    pub fleet: String,
    #[validate(length(min = 1))]
    pub leader: String,
    pub started_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<DateTime<Utc>>,
}

/// Metadata emitted for each sync fence operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "kebab-case")]
pub struct FenceMetadata {
    #[validate(length(min = 1))]
    pub fence_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
    pub state: FenceState,
    pub started_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    #[validate(nested)]
    pub lagging_hosts: Vec<HostRef>,
}

/// SSZ-wire representation of session metadata (timestamps as seconds).
#[cfg(feature = "ssz")]
#[derive(Debug, Clone, PartialEq, Eq, SszEncode, SszDecode)]
pub struct TagWire {
    pub key: Vec<u8>,
    pub value: Vec<u8>,
}

#[cfg(feature = "ssz")]
impl TryFrom<TagWire> for Tag {
    type Error = String;

    fn try_from(value: TagWire) -> Result<Self, Self::Error> {
        Ok(Tag {
            key: String::from_utf8(value.key).map_err(|_| "tag key not utf8".to_string())?,
            value: String::from_utf8(value.value).map_err(|_| "tag value not utf8".to_string())?,
        })
    }
}

#[cfg(feature = "ssz")]
impl From<&Tag> for TagWire {
    fn from(value: &Tag) -> Self {
        TagWire {
            key: value.key.as_bytes().to_vec(),
            value: value.value.as_bytes().to_vec(),
        }
    }
}

/// SSZ-wire host ref
#[cfg(feature = "ssz")]
#[derive(Debug, Clone, PartialEq, Eq, SszEncode, SszDecode)]
pub struct HostRefWire {
    pub name: Vec<u8>,
    pub os: Option<u8>,
}

#[cfg(feature = "ssz")]
impl TryFrom<HostRefWire> for HostRef {
    type Error = String;

    fn try_from(value: HostRefWire) -> Result<Self, Self::Error> {
        Ok(HostRef {
            name: String::from_utf8(value.name).map_err(|_| "host name not utf8".to_string())?,
            os: value.os.and_then(from_os_code),
        })
    }
}

#[cfg(feature = "ssz")]
impl From<&HostRef> for HostRefWire {
    fn from(value: &HostRef) -> Self {
        HostRefWire {
            name: value.name.as_bytes().to_vec(),
            os: value.os.map(to_os_code),
        }
    }
}

/// SSZ-wire representation of session metadata (timestamps as seconds).
#[cfg(feature = "ssz")]
#[derive(Debug, Clone, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SessionMetadataWire {
    pub id: Vec<u8>,
    pub fleet: Vec<u8>,
    pub leader: Vec<u8>,
    pub started_at: u64,
    pub completed_at: Option<u64>,
}

#[cfg(feature = "ssz")]
impl TryFrom<SessionMetadataWire> for SessionMetadata {
    type Error = String;

    fn try_from(value: SessionMetadataWire) -> Result<Self, Self::Error> {
        let started = chrono::DateTime::<Utc>::from_timestamp(value.started_at as i64, 0)
            .ok_or_else(|| "invalid started_at epoch".to_string())?;
        let completed = match value.completed_at {
            Some(ts) => Some(
                chrono::DateTime::<Utc>::from_timestamp(ts as i64, 0)
                    .ok_or_else(|| "invalid completed_at epoch".to_string())?,
            ),
            None => None,
        };

        Ok(SessionMetadata {
            id: String::from_utf8(value.id).map_err(|_| "session id not utf8".to_string())?,
            fleet: String::from_utf8(value.fleet).map_err(|_| "fleet name not utf8".to_string())?,
            leader: String::from_utf8(value.leader)
                .map_err(|_| "leader name not utf8".to_string())?,
            started_at: started,
            completed_at: completed,
        })
    }
}

#[cfg(feature = "ssz")]
impl From<&SessionMetadata> for SessionMetadataWire {
    fn from(value: &SessionMetadata) -> Self {
        SessionMetadataWire {
            id: value.id.as_bytes().to_vec(),
            fleet: value.fleet.as_bytes().to_vec(),
            leader: value.leader.as_bytes().to_vec(),
            started_at: value.started_at.timestamp() as u64,
            completed_at: value.completed_at.map(|dt| dt.timestamp() as u64),
        }
    }
}

/// SSZ-wire representation of fence metadata.
#[cfg(feature = "ssz")]
#[derive(Debug, Clone, PartialEq, Eq, SszEncode, SszDecode)]
pub struct FenceMetadataWire {
    pub fence_id: Vec<u8>,
    pub snapshot_id: Option<Vec<u8>>,
    pub state: u8,
    pub started_at: u64,
    pub completed_at: Option<u64>,
    pub lagging_hosts: Vec<HostRefWire>,
}

#[cfg(feature = "ssz")]
impl TryFrom<FenceMetadataWire> for FenceMetadata {
    type Error = String;

    fn try_from(value: FenceMetadataWire) -> Result<Self, Self::Error> {
        let started = chrono::DateTime::<Utc>::from_timestamp(value.started_at as i64, 0)
            .ok_or_else(|| "invalid fence started_at epoch".to_string())?;
        let completed = match value.completed_at {
            Some(ts) => Some(
                chrono::DateTime::<Utc>::from_timestamp(ts as i64, 0)
                    .ok_or_else(|| "invalid fence completed_at epoch".to_string())?,
            ),
            None => None,
        };

        Ok(FenceMetadata {
            fence_id: String::from_utf8(value.fence_id)
                .map_err(|_| "fence_id not utf8".to_string())?,
            snapshot_id: match value.snapshot_id {
                Some(s) => {
                    Some(String::from_utf8(s).map_err(|_| "snapshot_id not utf8".to_string())?)
                }
                None => None,
            },
            state: from_fence_state_code(value.state)
                .ok_or_else(|| "unknown fence state".to_string())?,
            started_at: started,
            completed_at: completed,
            lagging_hosts: value
                .lagging_hosts
                .into_iter()
                .map(HostRef::try_from)
                .collect::<Result<Vec<_>, _>>()?,
        })
    }
}

#[cfg(feature = "ssz")]
impl From<&FenceMetadata> for FenceMetadataWire {
    fn from(value: &FenceMetadata) -> Self {
        FenceMetadataWire {
            fence_id: value.fence_id.as_bytes().to_vec(),
            snapshot_id: value.snapshot_id.as_ref().map(|s| s.as_bytes().to_vec()),
            state: to_fence_state_code(value.state),
            started_at: value.started_at.timestamp() as u64,
            completed_at: value.completed_at.map(|dt| dt.timestamp() as u64),
            lagging_hosts: value.lagging_hosts.iter().map(HostRefWire::from).collect(),
        }
    }
}

#[cfg(feature = "ssz")]
#[derive(Debug, Clone, PartialEq, Eq, SszEncode, SszDecode)]
pub struct FilesetDescriptorWire {
    pub name: Vec<u8>,
    pub include: Vec<Vec<u8>>,
    pub exclude: Vec<Vec<u8>>,
    pub required: bool,
    pub dest: Vec<u8>,
}

#[cfg(feature = "ssz")]
impl TryFrom<FilesetDescriptorWire> for FilesetDescriptor {
    type Error = String;

    fn try_from(value: FilesetDescriptorWire) -> Result<Self, Self::Error> {
        Ok(FilesetDescriptor {
            name: String::from_utf8(value.name).map_err(|_| "fileset name not utf8".to_string())?,
            include: value
                .include
                .into_iter()
                .map(|p| String::from_utf8(p).map_err(|_| "include path not utf8".to_string()))
                .collect::<Result<_, _>>()?,
            exclude: value
                .exclude
                .into_iter()
                .map(|p| String::from_utf8(p).map_err(|_| "exclude path not utf8".to_string()))
                .collect::<Result<_, _>>()?,
            required: value.required,
            dest: String::from_utf8(value.dest).map_err(|_| "dest not utf8".to_string())?,
        })
    }
}

#[cfg(feature = "ssz")]
impl From<&FilesetDescriptor> for FilesetDescriptorWire {
    fn from(value: &FilesetDescriptor) -> Self {
        FilesetDescriptorWire {
            name: value.name.as_bytes().to_vec(),
            include: value.include.iter().map(|s| s.as_bytes().to_vec()).collect(),
            exclude: value.exclude.iter().map(|s| s.as_bytes().to_vec()).collect(),
            required: value.required,
            dest: value.dest.as_bytes().to_vec(),
        }
    }
}

#[cfg(feature = "ssz")]
#[derive(Debug, Clone, PartialEq, Eq, SszEncode, SszDecode)]
pub struct FilesetReceiptWire {
    pub name: Vec<u8>,
    pub dest: Vec<u8>,
    pub received: Vec<Vec<u8>>,
}

#[cfg(feature = "ssz")]
impl TryFrom<FilesetReceiptWire> for FilesetReceipt {
    type Error = String;

    fn try_from(value: FilesetReceiptWire) -> Result<Self, Self::Error> {
        Ok(FilesetReceipt {
            name: String::from_utf8(value.name)
                .map_err(|_| "fileset receipt name not utf8".to_string())?,
            dest: String::from_utf8(value.dest).map_err(|_| "fileset dest not utf8".to_string())?,
            received: value
                .received
                .into_iter()
                .map(|p| String::from_utf8(p).map_err(|_| "received path not utf8".to_string()))
                .collect::<Result<_, _>>()?,
        })
    }
}

#[cfg(feature = "ssz")]
impl From<&FilesetReceipt> for FilesetReceiptWire {
    fn from(value: &FilesetReceipt) -> Self {
        FilesetReceiptWire {
            name: value.name.as_bytes().to_vec(),
            dest: value.dest.as_bytes().to_vec(),
            received: value.received.iter().map(|s| s.as_bytes().to_vec()).collect(),
        }
    }
}

#[cfg(feature = "ssz")]
#[derive(Debug, Clone, PartialEq, Eq, SszEncode, SszDecode)]
pub struct HostExecutionResultWire {
    pub host: HostRefWire,
    pub os: u8,
    pub transport: u8,
    pub exit_code: u32,
    pub stdout: Option<Vec<u8>>,
    pub stderr: Option<Vec<u8>>,
    pub filesets: Vec<FilesetReceiptWire>,
}

#[cfg(feature = "ssz")]
impl TryFrom<HostExecutionResultWire> for HostExecutionResult {
    type Error = String;

    fn try_from(value: HostExecutionResultWire) -> Result<Self, Self::Error> {
        Ok(HostExecutionResult {
            host: HostRef::try_from(value.host)?,
            os: from_os_code(value.os).ok_or_else(|| "unknown os code".to_string())?,
            transport: from_transport_code(value.transport)
                .ok_or_else(|| "unknown transport code".to_string())?,
            path: None,
            exit_code: i32::from_le_bytes(value.exit_code.to_le_bytes()),
            stdout: value
                .stdout
                .map(|b| String::from_utf8(b).map_err(|_| "stdout not utf8".to_string()))
                .transpose()?,
            stderr: value
                .stderr
                .map(|b| String::from_utf8(b).map_err(|_| "stderr not utf8".to_string()))
                .transpose()?,
            filesets: value
                .filesets
                .into_iter()
                .map(FilesetReceipt::try_from)
                .collect::<Result<_, _>>()?,
        })
    }
}

#[cfg(feature = "ssz")]
impl From<&HostExecutionResult> for HostExecutionResultWire {
    fn from(value: &HostExecutionResult) -> Self {
        HostExecutionResultWire {
            host: HostRefWire::from(&value.host),
            os: to_os_code(value.os),
            transport: to_transport_code(value.transport),
            exit_code: u32::from_le_bytes(value.exit_code.to_le_bytes()),
            stdout: value.stdout.as_ref().map(|s| s.as_bytes().to_vec()),
            stderr: value.stderr.as_ref().map(|s| s.as_bytes().to_vec()),
            filesets: value.filesets.iter().map(FilesetReceiptWire::from).collect(),
        }
    }
}

#[cfg(feature = "ssz")]
#[derive(Debug, Clone, PartialEq, Eq, SszEncode, SszDecode)]
pub struct TargetSelectorWire {
    pub hosts: Vec<Vec<u8>>,
    pub tags: Vec<TagWire>,
    pub all: bool,
}

#[cfg(feature = "ssz")]
impl TryFrom<TargetSelectorWire> for TargetSelector {
    type Error = String;

    fn try_from(value: TargetSelectorWire) -> Result<Self, Self::Error> {
        Ok(TargetSelector {
            hosts: value
                .hosts
                .into_iter()
                .map(|h| String::from_utf8(h).map_err(|_| "host not utf8".to_string()))
                .collect::<Result<_, _>>()?,
            tags: value.tags.into_iter().map(Tag::try_from).collect::<Result<_, _>>()?,
            all: value.all,
        })
    }
}

#[cfg(feature = "ssz")]
impl From<&TargetSelector> for TargetSelectorWire {
    fn from(value: &TargetSelector) -> Self {
        TargetSelectorWire {
            hosts: value.hosts.iter().map(|h| h.as_bytes().to_vec()).collect(),
            tags: value.tags.iter().map(TagWire::from).collect(),
            all: value.all,
        }
    }
}

/// SSZ-wire equivalent of RunEverywhereOutcome (timestamp-friendly).
#[cfg(feature = "ssz")]
#[derive(Debug, Clone, PartialEq, Eq, SszEncode, SszDecode)]
pub struct RunEverywhereOutcomeWire {
    pub session: SessionMetadataWire,
    pub fence: Option<FenceMetadataWire>,
    pub results: Vec<HostExecutionResultWire>,
}

#[cfg(feature = "ssz")]
impl TryFrom<RunEverywhereOutcomeWire> for RunEverywhereOutcome {
    type Error = String;

    fn try_from(value: RunEverywhereOutcomeWire) -> Result<Self, Self::Error> {
        Ok(RunEverywhereOutcome {
            session: SessionMetadata::try_from(value.session)?,
            fence: match value.fence {
                Some(f) => Some(FenceMetadata::try_from(f)?),
                None => None,
            },
            results: value
                .results
                .into_iter()
                .map(HostExecutionResult::try_from)
                .collect::<Result<_, _>>()?,
        })
    }
}

#[cfg(feature = "ssz")]
impl From<&RunEverywhereOutcome> for RunEverywhereOutcomeWire {
    fn from(value: &RunEverywhereOutcome) -> Self {
        RunEverywhereOutcomeWire {
            session: SessionMetadataWire::from(&value.session),
            fence: value.fence.as_ref().map(FenceMetadataWire::from),
            results: value.results.iter().map(HostExecutionResultWire::from).collect(),
        }
    }
}

/// SSZ-wire request used over IPC; JSON/REST continues using RunEverywhereRequest.
#[cfg(feature = "ssz")]
#[derive(Debug, Clone, PartialEq, Eq, SszEncode, SszDecode)]
pub struct RunEverywhereRequestWire {
    pub selectors: TargetSelectorWire,
    pub transport_preference: Vec<u8>,
    pub filesets: Vec<FilesetDescriptorWire>,
}

#[cfg(feature = "ssz")]
impl TryFrom<RunEverywhereRequestWire> for RunEverywhereRequest {
    type Error = String;

    fn try_from(value: RunEverywhereRequestWire) -> Result<Self, Self::Error> {
        Ok(RunEverywhereRequest {
            selectors: TargetSelector::try_from(value.selectors)?,
            transport_preference: value
                .transport_preference
                .into_iter()
                .map(|c| from_transport_code(c).ok_or_else(|| "unknown transport code".to_string()))
                .collect::<Result<_, _>>()?,
            filesets: value
                .filesets
                .into_iter()
                .map(FilesetDescriptor::try_from)
                .collect::<Result<_, _>>()?,
        })
    }
}

#[cfg(feature = "ssz")]
impl From<&RunEverywhereRequest> for RunEverywhereRequestWire {
    fn from(value: &RunEverywhereRequest) -> Self {
        RunEverywhereRequestWire {
            selectors: TargetSelectorWire::from(&value.selectors),
            transport_preference: value
                .transport_preference
                .iter()
                .map(|t| to_transport_code(*t))
                .collect(),
            filesets: value.filesets.iter().map(FilesetDescriptorWire::from).collect(),
        }
    }
}

/// Fileset descriptor for `followers slurp` and run-everywhere artifact capture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "kebab-case")]
pub struct FilesetDescriptor {
    /// Identifier used in responses; must be URL- and path-safe.
    #[validate(custom(function = "validate_fileset_name"))]
    pub name: String,
    /// Relative include globs/paths from the workspace root.
    #[validate(custom(function = "validate_nonempty_relative_paths"))]
    pub include: Vec<String>,
    /// Relative exclude globs/paths from the workspace root.
    #[serde(default)]
    #[validate(custom(function = "validate_optional_relative_paths"))]
    pub exclude: Vec<String>,
    /// Whether the fileset is required for success aggregation.
    #[serde(default)]
    pub required: bool,
    /// Destination folder for downloaded artifacts (relative path on leader).
    #[validate(custom(function = "validate_relative_path"))]
    pub dest: String,
}

fn validate_fileset_name(name: &str) -> Result<(), ValidationError> {
    if FILESET_NAME_RE.is_match(name) {
        Ok(())
    } else {
        Err(ValidationError::new("invalid_fileset_name"))
    }
}

fn validate_nonempty_relative_paths(paths: &Vec<String>) -> Result<(), ValidationError> {
    if paths.is_empty() {
        return Err(ValidationError::new("empty_paths"));
    }
    validate_optional_relative_paths(paths)
}

fn validate_optional_relative_paths(paths: &Vec<String>) -> Result<(), ValidationError> {
    for path in paths {
        validate_relative_path(path)?;
    }
    Ok(())
}

fn validate_relative_path(path: &str) -> Result<(), ValidationError> {
    let candidate = Path::new(path);
    if candidate.is_absolute() || path.starts_with("../") || path.starts_with("..\\") {
        return Err(ValidationError::new("path_must_be_relative"));
    }
    if path.trim().is_empty() {
        return Err(ValidationError::new("empty_path"));
    }
    Ok(())
}

/// Connectivity metadata captured during path fixation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "kebab-case")]
pub struct PathMetadata {
    pub method: TransportMethod,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<u64>,
}

/// Outcome for an individual follower host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "kebab-case")]
pub struct HostExecutionResult {
    #[validate(nested)]
    pub host: HostRef,
    pub os: OperatingSystem,
    pub transport: TransportMethod,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[validate(nested)]
    pub path: Option<PathMetadata>,
    pub exit_code: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    #[serde(default)]
    #[validate(nested)]
    pub filesets: Vec<FilesetReceipt>,
}

/// Result for a single fileset returned by a follower.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "kebab-case")]
pub struct FilesetReceipt {
    #[validate(length(min = 1))]
    pub name: String,
    /// Resolved destination path on the leader.
    #[validate(custom(function = "validate_relative_path"))]
    pub dest: String,
    /// Relative paths received from this host.
    #[serde(default)]
    #[validate(custom(function = "validate_optional_relative_paths"))]
    pub received: Vec<String>,
}

/// Aggregated run-everywhere result envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "kebab-case")]
pub struct RunEverywhereOutcome {
    #[validate(nested)]
    pub session: SessionMetadata,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[validate(nested)]
    pub fence: Option<FenceMetadata>,
    #[serde(default)]
    #[validate(nested)]
    pub results: Vec<HostExecutionResult>,
}

impl RunEverywhereOutcome {
    /// Aggregate exit code: non-zero when any host failed.
    pub fn aggregate_exit_code(&self) -> i32 {
        if self.results.iter().any(|r| r.exit_code != 0) {
            1
        } else {
            0
        }
    }

    /// Names of hosts that reported non-zero exits.
    pub fn failed_hosts(&self) -> Vec<String> {
        self.results
            .iter()
            .filter(|r| r.exit_code != 0)
            .map(|r| r.host.name.clone())
            .collect()
    }
}

/// Request payload for run-everywhere style operations (used by CLI/REST).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "kebab-case")]
pub struct RunEverywhereRequest {
    #[validate(nested)]
    pub selectors: TargetSelector,
    #[serde(default = "TransportMethod::preference_order")]
    pub transport_preference: Vec<TransportMethod>,
    #[validate(nested)]
    pub filesets: Vec<FilesetDescriptor>,
}

/// Union envelope for SSZ-framed run-everywhere control-plane messages.
#[cfg(feature = "ssz")]
#[derive(Debug, Clone, PartialEq, SszEncode, SszDecode)]
#[ssz(enum_behaviour = "union")]
pub enum RunEverywhereFrame {
    Session(SessionMetadataWire),
    Fence(FenceMetadataWire),
    Result(HostExecutionResultWire),
    Summary(RunEverywhereOutcomeWire),
    Request(RunEverywhereRequestWire),
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    /// Verifies that fileset name validation accepts alphanumeric names with
    /// underscores/hyphens and rejects names containing spaces or special characters.
    #[test]
    fn fileset_name_validation_rejects_invalid_chars() {
        assert!(validate_fileset_name("artifacts_v1").is_ok());
        assert!(validate_fileset_name("bad name").is_err());
    }

    /// Verifies that TargetSelector prioritizes explicit host names over tag filters
    /// when both are specified, selecting only the named hosts.
    #[test]
    fn selector_prioritizes_hosts_over_tags() {
        let hosts = vec![
            FleetHost {
                name: "leader".into(),
                os: OperatingSystem::Linux,
                tags: vec![Tag {
                    key: "role".into(),
                    value: "leader".into(),
                }],
                transports: TransportMethod::preference_order(),
                workspace_dir: None,
            },
            FleetHost {
                name: "mac-01".into(),
                os: OperatingSystem::Macos,
                tags: vec![Tag {
                    key: "os".into(),
                    value: "macos".into(),
                }],
                transports: TransportMethod::preference_order(),
                workspace_dir: None,
            },
        ];

        let selector = TargetSelector {
            hosts: vec!["leader".into()],
            tags: vec![Tag {
                key: "os".into(),
                value: "macos".into(),
            }],
            all: false,
        };

        let matched = selector.select(&hosts);
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].name, "leader");
    }

    /// Verifies that RunEverywhereOutcome.aggregate_exit_code() returns non-zero
    /// when any host reports a failure and correctly identifies the failed hosts.
    #[test]
    fn run_everywhere_outcome_exit_code_is_non_zero_on_failure() {
        let outcome = RunEverywhereOutcome {
            session: SessionMetadata {
                id: "s1".into(),
                fleet: "default".into(),
                leader: "leader".into(),
                started_at: Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap(),
                completed_at: None,
            },
            fence: None,
            results: vec![
                HostExecutionResult {
                    host: HostRef {
                        name: "linux-01".into(),
                        os: Some(OperatingSystem::Linux),
                    },
                    os: OperatingSystem::Linux,
                    transport: TransportMethod::Direct,
                    path: None,
                    exit_code: 0,
                    stdout: None,
                    stderr: None,
                    filesets: Vec::new(),
                },
                HostExecutionResult {
                    host: HostRef {
                        name: "mac-01".into(),
                        os: Some(OperatingSystem::Macos),
                    },
                    os: OperatingSystem::Macos,
                    transport: TransportMethod::Connect,
                    path: None,
                    exit_code: 1,
                    stdout: None,
                    stderr: None,
                    filesets: Vec::new(),
                },
            ],
        };

        assert_eq!(outcome.aggregate_exit_code(), 1);
        assert_eq!(outcome.failed_hosts(), vec!["mac-01".to_string()]);
    }
}
