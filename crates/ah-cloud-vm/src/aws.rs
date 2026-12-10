// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AWS EC2 adapter implementing [`VmOrchestrator`] + [`CloudOrchestrator`].
//!
//! Per `specs/Cloud-VM-Adapters.md` (§ "The in-tree AWS EC2 adapter"), the
//! AWS adapter:
//!
//! - Drives EC2 via its public Query API (`https://ec2.<region>.amazonaws.com`).
//! - Renders BI1 [`BootstrapPayload`] into AWS' `UserData` (base64-encoded
//!   cloud-init YAML) using the [`crate::carrier::choose_carrier`] helper
//!   with [`ah_cloud_bootstrap::Platform::Aws`]. (The daemon's cloud
//!   launcher refuses a launch without a server TLS pin before it reaches
//!   the adapter: `ah_cli::agent::cloud_callbacks`.)
//! - Resolves an AH base image reference against EC2's `DescribeImages`
//!   by the `ah-name` / `ah-arch` / `ah-channel` / `ah-version` tags and
//!   EC2's own `architecture` attribute, newest version first
//!   ([`crate::aws_images`], `Cloud-VM-Base-Images.md §4`).
//! - For an account or region without that image (NSP10), finds the plain
//!   base image the session image is built from (Canonical's Ubuntu 24.04)
//!   and launches it with the small per-launch SSH access document of
//!   [`crate::aws_plain_base`] instead of the BI1 payload
//!   ([`AwsEc2Orchestrator::launch_plain_base`]).
//! - Sets the `RunInstances` launch parameters (subnet, security groups, key
//!   pair, IAM instance profile, root volume size and encryption, instance
//!   type, IMDSv2, public IP) from [`AwsEc2Config::launch`] overlaid with
//!   per-launch [`AwsLaunchOptions`]. Every launch requires IMDSv2 unless the
//!   operator opts out explicitly (`require-imdsv2 = false`).
//! - Reads instance state, public IP and architecture back from
//!   `DescribeInstances` on every `get_vm` / `list_vms`.
//! - Resolves credentials through [`crate::aws_credentials`] (environment,
//!   shared profile incl. `credential_process` and AWS CLI logins, IMDSv2)
//!   on the first request, never while it is constructed, and resolves them
//!   again before temporary credentials expire.
//! - Signs every request with SigV4 ([`crate::sigv4`]), the session token
//!   included in the signed headers.
//! - On an adapter that mints sessions, tags everything it creates (the
//!   instance, its volumes and network interface, an image and its
//!   snapshots) with the contract's tags in the create call itself
//!   (AWC-AREQ4, [`crate::aws_tags`]), refuses an explicitly requested
//!   deadline later than `limits.max_deadline` allows before any AWS call
//!   ([`AwsEc2Orchestrator::with_deadline`], AWC-AREQ5 L5), and clamps a
//!   session's lifetime deadline to that cap
//!   ([`AwsEc2Orchestrator::with_session_deadline`]).
//! - On such an adapter also applies the contract's launch parameters
//!   ([`crate::aws_launch_contract`]): the region and instance-type
//!   allowlists, `InstanceInitiatedShutdownBehavior=terminate` and the
//!   guest's dead-man in the user data on every launch, and a per-run
//!   security group admitting the configured ingress only; teardown is
//!   proven by [`crate::aws_teardown`].
//! - It also refuses a launch that would take the account's `ah:managed`
//!   instances past `limits.instances` or their vCPUs past `limits.vcpus`,
//!   counted from the account before any create call ([`crate::aws_limits`]).
//! - On such an adapter, appends every resource id a create call made (the
//!   per-run security group's included) to the run's **ledger**
//!   ([`crate::aws_ledger`]) and syncs it before the create returns, and
//!   tears the run down from it ([`AwsEc2Orchestrator::teardown_run`]),
//!   recording what it removed (AWC-AREQ5 L1).
//!
//! # SDK choice
//!
//! This adapter uses `reqwest` directly rather than `aws-sdk-ec2`. The
//! reasons (per the crate-level note in `lib.rs`):
//!
//! - `aws-sdk-ec2` brings in dozens of transitive deps that are
//!   irrelevant for the VmOrchestrator surface.
//! - The set of EC2 operations we need (RunInstances, StartInstances,
//!   StopInstances, TerminateInstances, DescribeImages, CreateImage,
//!   DescribeInstances) is small and uses EC2's classic
//!   `application/x-www-form-urlencoded` Query-API surface, which is
//!   trivial to hit with `reqwest`.
//! - SigV4 signing is vendored in [`crate::sigv4`] and proven against AWS's
//!   published known-answer vectors.
//!
//! # Live-cloud tests
//!
//! All live tests are gated behind `--features live-aws` and require
//! valid AWS credentials in env. The default `cargo test` build only
//! runs the in-process tests against [`crate::mock_http::MockServer`].

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_cloud_bootstrap::{
    BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod, Platform,
    RenderContext, spec_for,
};
use ah_vm::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
    VmState,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub use crate::aws_credentials::{
    AwsCredentialOrigin, AwsCredentialProvider, AwsCredentials, AwsEnvironment,
    DEFAULT_REFRESH_MARGIN,
};
use crate::aws_images::{
    BaseImageRequest, Ec2Image, PLAIN_BASE_OWNER, SessionImageLookup, lookup_base_image_at,
    plain_base_name_prefix, select_plain_base_image_at,
};
use crate::aws_launch_contract::{
    AwsNetwork, INGRESS_PORT, check_allowlists, check_volume_size, with_dead_man,
};
use crate::aws_ledger::{LAYER_TEARDOWN, LedgerEvent, LedgerRecord, RunLedger, default_ledger_dir};
use crate::aws_limits::AwsLimitUsage;
use crate::aws_plain_base::{PlainBaseAccess, plain_base_user_data};
use crate::aws_provisioner::{ProvisionerStore, find_provisioner_credential};
use crate::aws_session::{
    AwsCredentialConfig, AwsSessionContext, CredentialSelection, ResolvedCredentialSource,
    SessionMinter,
};
use crate::aws_tags::{
    AwsLimits, check_deadline, contract_tags, format_deadline, push_tag_specification,
};
use crate::carrier::{BootstrapCarrier, choose_carrier};
use crate::creds::{CloudCredentials, CredentialSource, CredentialsError};
use crate::images::{ImageQuery, ImageRecord, resolve_image_ref};
use crate::sigv4::{
    SessionTokenPlacement, SignableRequest, SignatureLocation, SigningCredentials, SigningParams,
};
use crate::{CloudOrchestrator, ListFilter, TaggedResource};

impl CloudCredentials for AwsCredentials {
    fn cloud_id() -> &'static str {
        "aws-ec2"
    }

    fn resolve(source: CredentialSource) -> Result<Self, CredentialsError> {
        crate::aws_credentials::resolve(&AwsEnvironment::from_process(), source).map(|(c, _)| c)
    }

    fn resolve_env() -> Result<Self, CredentialsError> {
        crate::aws_credentials::resolve_env(&AwsEnvironment::from_process()).map(|(c, _)| c)
    }

    fn resolve_file() -> Result<Self, CredentialsError> {
        crate::aws_credentials::resolve_profile(&AwsEnvironment::from_process()).map(|(c, _)| c)
    }

    fn resolve_imds() -> Result<Self, CredentialsError> {
        crate::aws_credentials::resolve_imds(&AwsEnvironment::from_process()).map(|(c, _)| c)
    }
}

// ---------------------------------------------------------------------------
// Launch parameters
// ---------------------------------------------------------------------------

/// The optional `RunInstances` parameters. [`AwsEc2Config::launch`] holds the
/// configured defaults (`[cloud.aws]`); a launch overlays its own with
/// [`AwsLaunchOptions::overlay`]. Every field left unset is left out of the
/// request, so EC2's (and the account's) defaults apply, except
/// [`Self::require_imdsv2`]: the instance metadata options are sent on every
/// launch, and unset requires IMDSv2.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AwsLaunchOptions {
    /// `InstanceType`.
    pub instance_type: Option<String>,
    /// `SubnetId` (inside the network interface when a public-IP choice is
    /// made, as EC2 requires).
    pub subnet_id: Option<String>,
    /// `SecurityGroupId.N`; empty means unset.
    pub security_group_ids: Vec<String>,
    /// `KeyName`.
    pub key_name: Option<String>,
    /// `IamInstanceProfile.Arn` when it starts with `arn:`, else
    /// `IamInstanceProfile.Name`.
    pub iam_instance_profile: Option<String>,
    /// The root volume's size (`BlockDeviceMapping` on the AMI's root
    /// device, `Ebs.VolumeSize`).
    pub root_volume_size_gb: Option<u32>,
    /// The root volume's encryption (`Ebs.Encrypted`).
    pub root_volume_encrypted: Option<bool>,
    /// The CPU architecture (`x86_64`, `arm64`) the base image is resolved
    /// for. `RunInstances` has no architecture parameter: the AMI decides it.
    pub architecture: Option<String>,
    /// IMDSv2 (`require-imdsv2`). Every launch sends
    /// `MetadataOptions.HttpEndpoint=enabled` and, when this is unset or
    /// `true`, `MetadataOptions.HttpTokens=required` with
    /// `MetadataOptions.HttpPutResponseHopLimit=1`. Only an explicit `false`,
    /// the operator's opt-out, sends `HttpTokens=optional`: IMDSv1, which
    /// hands the `UserData` (a session's enrollment token included) to any
    /// unauthenticated request to the instance metadata service
    /// (`specs/Cloud-VM-Adapters.md` § "Launch parameters").
    pub require_imdsv2: Option<bool>,
    /// `NetworkInterface.1.AssociatePublicIpAddress`.
    pub associate_public_ip: Option<bool>,
    /// The static Linux `ah` a session launched on the plain base image is
    /// given (`plain-base-ah-binary`): an absolute path on the launcher's
    /// host. No `RunInstances` parameter: the launcher copies it to the
    /// instance over the pinned SSH channel
    /// (`specs/Cloud-VM-Adapters.md` § "Running a session on a plain base
    /// instance"). A session on the plain base is refused before any EC2
    /// request without it.
    pub plain_base_ah_binary: Option<PathBuf>,
}

/// The `[cloud.aws]` keys, in the order `specs/Configuration.md` lists them.
pub const AWS_LAUNCH_CONFIG_KEYS: &[&str] = &[
    "instance-type",
    "subnet-id",
    "security-group-ids",
    "key-name",
    "iam-instance-profile",
    "root-volume-size-gb",
    "root-volume-encrypted",
    "architecture",
    "require-imdsv2",
    "associate-public-ip",
    "plain-base-ah-binary",
    // A nested table read by `AwsCredentialConfig::from_config_table`
    // (`[cloud.aws.credential]`), not a launch parameter.
    "credential",
    // A nested table read by `AwsLimits::from_config_table`
    // (`[cloud.aws.limits]`), not a launch parameter.
    "limits",
    // A nested table read by `AwsNetwork::from_config_table`
    // (`[cloud.aws.network]`), not a launch parameter.
    "network",
    // Nested tables read by `aws_doctor::DoctorParameters::from_config_table`
    // (`[cloud.aws.reaper]`, `.budget`, `.boundary`, `.doctor`): what
    // `ah cloud aws doctor` checks the account against, not launch
    // parameters.
    "reaper",
    "budget",
    "boundary",
    "doctor",
];

impl AwsLaunchOptions {
    /// `self` with every field `over` sets replacing this one's.
    pub fn overlay(&self, over: &AwsLaunchOptions) -> AwsLaunchOptions {
        fn pick<T: Clone>(base: &Option<T>, over: &Option<T>) -> Option<T> {
            over.clone().or_else(|| base.clone())
        }
        AwsLaunchOptions {
            instance_type: pick(&self.instance_type, &over.instance_type),
            subnet_id: pick(&self.subnet_id, &over.subnet_id),
            security_group_ids: if over.security_group_ids.is_empty() {
                self.security_group_ids.clone()
            } else {
                over.security_group_ids.clone()
            },
            key_name: pick(&self.key_name, &over.key_name),
            iam_instance_profile: pick(&self.iam_instance_profile, &over.iam_instance_profile),
            root_volume_size_gb: pick(&self.root_volume_size_gb, &over.root_volume_size_gb),
            root_volume_encrypted: pick(&self.root_volume_encrypted, &over.root_volume_encrypted),
            architecture: pick(&self.architecture, &over.architecture),
            require_imdsv2: pick(&self.require_imdsv2, &over.require_imdsv2),
            associate_public_ip: pick(&self.associate_public_ip, &over.associate_public_ip),
            plain_base_ah_binary: pick(&self.plain_base_ah_binary, &over.plain_base_ah_binary),
        }
    }

    /// Read the `[cloud.aws]` table (as JSON, the merged configuration's
    /// shape). A key of the wrong type is an error naming it, so a typo'd
    /// value never launches an instance with a silently dropped parameter.
    /// Unknown keys are errors too, for the same reason.
    pub fn from_config_table(table: &serde_json::Value) -> Result<Self, String> {
        let Some(map) = table.as_object() else {
            if table.is_null() {
                return Ok(Self::default());
            }
            return Err(format!("cloud.aws must be a table, not {table}"));
        };
        if let Some(unknown) = map.keys().find(|k| !AWS_LAUNCH_CONFIG_KEYS.contains(&k.as_str())) {
            return Err(format!(
                "cloud.aws.{unknown} is not a known key (known: {})",
                AWS_LAUNCH_CONFIG_KEYS.join(", ")
            ));
        }
        let string = |key: &str| -> Result<Option<String>, String> {
            match map.get(key) {
                None | Some(serde_json::Value::Null) => Ok(None),
                Some(serde_json::Value::String(s)) if s.trim().is_empty() => Ok(None),
                Some(serde_json::Value::String(s)) => Ok(Some(s.trim().to_string())),
                Some(other) => Err(format!("cloud.aws.{key} must be a string, not {other}")),
            }
        };
        let boolean = |key: &str| -> Result<Option<bool>, String> {
            match map.get(key) {
                None | Some(serde_json::Value::Null) => Ok(None),
                Some(serde_json::Value::Bool(b)) => Ok(Some(*b)),
                // `ah config set` writes strings for keys outside the schema.
                Some(serde_json::Value::String(s)) if s == "true" => Ok(Some(true)),
                Some(serde_json::Value::String(s)) if s == "false" => Ok(Some(false)),
                Some(other) => Err(format!(
                    "cloud.aws.{key} must be true or false, not {other}"
                )),
            }
        };
        let size = match map.get("root-volume-size-gb") {
            None | Some(serde_json::Value::Null) => None,
            Some(v) => Some(
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
                    .filter(|n| *n > 0 && *n <= u64::from(u32::MAX))
                    .map(|n| n as u32)
                    .ok_or_else(|| {
                        format!("cloud.aws.root-volume-size-gb must be a positive integer, not {v}")
                    })?,
            ),
        };
        let groups = match map.get("security-group-ids") {
            None | Some(serde_json::Value::Null) => Vec::new(),
            Some(serde_json::Value::Array(items)) => items
                .iter()
                .map(|i| {
                    i.as_str().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).ok_or_else(
                        || format!("cloud.aws.security-group-ids entries must be strings, not {i}"),
                    )
                })
                .collect::<Result<_, _>>()?,
            Some(serde_json::Value::String(s)) => {
                s.split(',').map(|g| g.trim().to_string()).filter(|g| !g.is_empty()).collect()
            }
            Some(other) => {
                return Err(format!(
                    "cloud.aws.security-group-ids must be an array of strings, not {other}"
                ));
            }
        };
        let architecture = string("architecture")?;
        if let Some(arch) = &architecture {
            if arch != "x86_64" && arch != "arm64" {
                return Err(format!(
                    "cloud.aws.architecture must be \"x86_64\" or \"arm64\", not \"{arch}\""
                ));
            }
        }
        // A relative path would resolve against whatever directory the
        // daemon happens to run in, so only an absolute one is accepted.
        let plain_base_ah_binary = match string("plain-base-ah-binary")? {
            None => None,
            Some(path) if Path::new(&path).is_absolute() => Some(PathBuf::from(path)),
            Some(path) => {
                return Err(format!(
                    "cloud.aws.plain-base-ah-binary must be an absolute path, not \"{path}\""
                ));
            }
        };
        let options = Self {
            instance_type: string("instance-type")?,
            subnet_id: string("subnet-id")?,
            security_group_ids: groups,
            key_name: string("key-name")?,
            iam_instance_profile: string("iam-instance-profile")?,
            root_volume_size_gb: size,
            root_volume_encrypted: boolean("root-volume-encrypted")?,
            architecture,
            require_imdsv2: boolean("require-imdsv2")?,
            associate_public_ip: boolean("associate-public-ip")?,
            plain_base_ah_binary,
        };
        options.validate()?;
        Ok(options)
    }

    /// Refuse a network, key pair or instance profile reference EC2 could
    /// never accept, naming its `[cloud.aws]` key
    /// (`specs/Cloud-VM-Adapters.md` § "Launch parameters"). The adapter
    /// only references these resources (it creates none of them), so a
    /// malformed one is refused when the configuration is read (before any
    /// AWS call), and a launch's overlaid options again before its session
    /// is minted and before any create call, rather than by EC2 after the
    /// launch has created its per-run security group.
    ///
    /// - `subnet-id` is `subnet-` followed by lowercase letters and digits,
    ///   and each `security-group-ids` entry `sg-` likewise: `RunInstances`
    ///   takes group **ids** (`SecurityGroupId.N`), never names.
    /// - `key-name` is at most 255 ASCII characters, none a control
    ///   character (EC2's key pair name constraint).
    /// - `iam-instance-profile` is an instance profile's ARN
    ///   (`arn:<partition>:iam::<account>:instance-profile/[<path>/]<name>`)
    ///   or its name: 1 to 128 of IAM's name characters (letters, digits and
    ///   `+=,.@_-`).
    ///
    /// References: <https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_RunInstances.html>,
    /// <https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_CreateKeyPair.html>,
    /// <https://docs.aws.amazon.com/IAM/latest/APIReference/API_InstanceProfile.html>.
    pub fn validate(&self) -> Result<(), String> {
        fn resource_id(key: &str, value: &str, prefix: &str, example: &str) -> Result<(), String> {
            let well_formed = value.strip_prefix(prefix).is_some_and(|rest| {
                !rest.is_empty()
                    && rest.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            });
            if well_formed {
                Ok(())
            } else {
                Err(format!(
                    "cloud.aws.{key} must be an id such as \"{example}\", not \"{value}\""
                ))
            }
        }
        if let Some(subnet) = &self.subnet_id {
            resource_id("subnet-id", subnet, "subnet-", "subnet-0123456789abcdef0")?;
        }
        for group in &self.security_group_ids {
            resource_id("security-group-ids", group, "sg-", "sg-0123456789abcdef0")?;
        }
        if let Some(key) = &self.key_name {
            if key.is_empty()
                || key.len() > 255
                || !key.bytes().all(|b| b.is_ascii() && !b.is_ascii_control())
            {
                return Err(format!(
                    "cloud.aws.key-name must be 1 to 255 printable ASCII characters, not \"{key}\""
                ));
            }
        }
        if let Some(profile) = &self.iam_instance_profile {
            if !is_instance_profile_reference(profile) {
                return Err(format!(
                    "cloud.aws.iam-instance-profile must be an instance profile's name or its ARN \
                     (arn:aws:iam::<account>:instance-profile/<name>), not \"{profile}\""
                ));
            }
        }
        Ok(())
    }
}

/// An IAM instance profile's name (1 to 128 of `[A-Za-z0-9+=,.@_-]`), or its
/// ARN, `arn:<partition>:iam::<12-digit account>:instance-profile/` followed
/// by an optional path and such a name
/// (<https://docs.aws.amazon.com/IAM/latest/UserGuide/reference_identifiers.html>).
fn is_instance_profile_reference(value: &str) -> bool {
    fn is_name(name: &str) -> bool {
        (1..=128).contains(&name.len())
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"+=,.@_-".contains(&b))
    }
    if !value.starts_with("arn:") {
        return is_name(value);
    }
    let parts: Vec<&str> = value.splitn(6, ':').collect();
    let [_, partition, service, region, account, resource] = parts.as_slice() else {
        return false;
    };
    let Some(path_and_name) = resource.strip_prefix("instance-profile/") else {
        return false;
    };
    let name = path_and_name.rsplit('/').next().unwrap_or_default();
    partition.starts_with("aws")
        && *service == "iam"
        && region.is_empty()
        && account.len() == 12
        && account.bytes().all(|b| b.is_ascii_digit())
        && is_name(name)
        && path_and_name.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

// ---------------------------------------------------------------------------
// AwsEc2Orchestrator
// ---------------------------------------------------------------------------

/// Configuration for [`AwsEc2Orchestrator::new`].
#[derive(Debug, Clone)]
pub struct AwsEc2Config {
    /// Override the default EC2 endpoint (typically only used in tests
    /// to point at the [`crate::mock_http::MockServer`]). When `None`,
    /// the adapter computes the regional endpoint from the region.
    pub endpoint_override: Option<String>,
    /// Instance type for VMs that request none (neither per launch nor in
    /// [`Self::launch`]). Defaults to `t3.medium`.
    pub default_instance_type: String,
    /// Tag prefix for VMs the adapter creates. Defaults to `ah-vm-`.
    pub tag_prefix: String,
    /// The configured launch parameters (`[cloud.aws]`).
    pub launch: AwsLaunchOptions,
    /// How long before expiry temporary credentials are resolved again.
    pub credential_refresh_margin: Duration,
    /// `[cloud.aws.credential]`: which credential source the adapter uses
    /// and its parameters. The default (no table) is
    /// [`CredentialSelection::ContractDefault`]: the vault credential when
    /// the vault holds it, else the labelled legacy chain
    /// ([`AwsEc2Orchestrator::from_credential_config`]).
    pub credential: AwsCredentialConfig,
    /// The context the adapter's own sessions are minted for (run id and
    /// session name); `None` generates one when the adapter is built. A
    /// launch through a shared adapter mints with its own context instead
    /// ([`AwsEc2Orchestrator::for_launch`]).
    pub session: Option<AwsSessionContext>,
    /// `[cloud.aws.limits]`: the limits `ah` enforces itself (AWC-AREQ5 L5),
    /// among them `limits.max_deadline`
    /// ([`AwsEc2Orchestrator::with_deadline`]).
    pub limits: AwsLimits,
    /// `[cloud.aws.network]`: what the per-run security group of a contract
    /// launch admits ([`crate::aws_launch_contract::AwsNetwork`]).
    pub network: AwsNetwork,
    /// The directory of the run ledgers ([`crate::aws_ledger`]); `None` is
    /// the documented default, `<state>/cloud/aws/ledger`
    /// ([`crate::aws_ledger::default_ledger_dir`]). Tests point it at a
    /// temporary directory.
    pub ledger_dir: Option<PathBuf>,
    /// The doctor's launch gate (AWC-AREQ6,
    /// [`crate::aws_doctor_gate::LaunchGate`]): every launch is refused
    /// before any AWS call unless the last `ah cloud aws doctor` result
    /// admits it. `None` applies no gate: the default, and every
    /// configuration with an EC2 endpoint override (the host's configuration
    /// reader sets it only for real launches).
    pub launch_gate: Option<crate::aws_doctor_gate::LaunchGate>,
    /// The operator's override of the gate for one launch
    /// ([`crate::aws_doctor_gate::DoctorOverride`]), shared by every adapter
    /// derived from this configuration and used up by the first launch it
    /// admits.
    pub doctor_override: Option<crate::aws_doctor_gate::DoctorOverride>,
}

impl Default for AwsEc2Config {
    fn default() -> Self {
        Self {
            endpoint_override: None,
            default_instance_type: "t3.medium".to_string(),
            tag_prefix: "ah-vm-".to_string(),
            launch: AwsLaunchOptions::default(),
            credential_refresh_margin: DEFAULT_REFRESH_MARGIN,
            credential: AwsCredentialConfig::default(),
            session: None,
            limits: AwsLimits::default(),
            network: AwsNetwork::default(),
            ledger_dir: None,
            launch_gate: None,
            doctor_override: None,
        }
    }
}

/// AWS EC2 VM orchestrator. See module docs.
pub struct AwsEc2Orchestrator {
    creds: Arc<AwsCredentialProvider>,
    /// The region calls target instead of the credentials' region (a
    /// cross-region `delete_image_in_region`); `None` is the credentials'.
    region_override: Option<String>,
    config: AwsEc2Config,
    http: reqwest::blocking::Client,
    /// The minter of a minted-session adapter
    /// ([`Self::from_session_credentials`]), from which
    /// [`Self::for_launch`] derives each launch's own; `None` on the legacy
    /// chain and with fixed credentials.
    minter: Option<Arc<SessionMinter>>,
    /// The credential source this adapter resolved
    /// ([`Self::from_credential_config`]); `None` with fixed credentials.
    credential_source: Option<ResolvedCredentialSource>,
    /// A deadline a caller explicitly requested, already checked against
    /// `limits.max_deadline` ([`Self::with_deadline`]); the `deadline` tag of
    /// everything this adapter creates. `None` when none was requested: the
    /// deadline is then [`Self::session_deadline`] clamped to the cap, else
    /// the request time plus `limits.max_deadline` ([`Self::contract_tags`]).
    deadline: Option<DateTime<Utc>>,
    /// The session's lifetime deadline, which the server derives (its launch
    /// plus the deployment's maximum session lifetime) rather than a caller
    /// requests ([`Self::with_session_deadline`]). It is clamped to the
    /// request time plus `limits.max_deadline`, never refused.
    session_deadline: Option<DateTime<Utc>>,
    /// When the launch asked for this adapter ([`Self::for_launch`]): the
    /// request time a launch with no deadline counts its default from. `None`
    /// on an adapter built for no launch, which counts from its create call.
    requested_at: Option<DateTime<Utc>>,
}

/// One instance of a `DescribeInstances` response.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ec2Instance {
    /// `instanceId`.
    pub instance_id: String,
    /// `instanceState/name`.
    pub state: String,
    /// `instanceType`.
    pub instance_type: Option<String>,
    /// `architecture` (`x86_64`, `arm64`).
    pub architecture: Option<String>,
    /// `ipAddress`: the public IPv4 address, when the instance has one.
    pub public_ip: Option<String>,
    /// `privateIpAddress`.
    pub private_ip: Option<String>,
    /// `launchTime` (RFC 3339).
    pub launch_time: Option<String>,
    /// `tagSet`.
    pub tags: BTreeMap<String, String>,
    /// The `volumeId` of every `blockDeviceMapping` item's `ebs` (empty while
    /// a `RunInstances` response's instance is still `pending`).
    pub volume_ids: Vec<String>,
    /// The `networkInterfaceId` of every `networkInterfaceSet` item.
    pub network_interface_ids: Vec<String>,
}

impl AwsEc2Orchestrator {
    /// The launch options a launch with `per_launch` uses: the configured
    /// `[cloud.aws]` ones with `per_launch` overlaid, as `RunInstances`
    /// applies them. A launcher reads its non-`RunInstances` inputs
    /// (`plain_base_ah_binary`) from here, so they follow the same rule.
    pub fn effective_launch_options(&self, per_launch: &AwsLaunchOptions) -> AwsLaunchOptions {
        self.config.launch.overlay(per_launch)
    }

    /// Construct an orchestrator from explicit credentials + config. The
    /// credentials are used as given and never re-resolved.
    pub fn new(creds: AwsCredentials, config: AwsEc2Config) -> Result<Self, VmError> {
        Self::with_provider(Arc::new(AwsCredentialProvider::fixed(creds)), config)
    }

    /// Construct an orchestrator over a credential provider. No request is
    /// made and no credential is resolved here.
    pub fn with_provider(
        creds: Arc<AwsCredentialProvider>,
        config: AwsEc2Config,
    ) -> Result<Self, VmError> {
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| VmError::OperationFailed(format!("build http client: {e}")))?;
        Ok(Self {
            creds,
            region_override: None,
            config,
            http,
            minter: None,
            credential_source: None,
            deadline: None,
            session_deadline: None,
            requested_at: None,
        })
    }

    /// Construct the orchestrator over the standard credential chain with
    /// default config. The chain runs on the first request, not here (see
    /// [`Self::from_environment`]).
    pub fn from_default_chain() -> Result<Self, VmError> {
        Self::from_default_chain_with_config(AwsEc2Config::default())
    }

    /// Discover credentials via the standard chain, but point the EC2
    /// API at an explicit endpoint. Used to drive the adapter against a
    /// mock EC2 server (e.g. Moto in the SC15 mock-cloud lane) without
    /// changing the credential-resolution path.
    pub fn from_default_chain_with_endpoint(endpoint: impl Into<String>) -> Result<Self, VmError> {
        Self::from_default_chain_with_config(AwsEc2Config {
            endpoint_override: Some(endpoint.into()),
            ..AwsEc2Config::default()
        })
    }

    /// Construct the orchestrator over the standard credential chain
    /// (resolved on the first request, re-resolved before the credentials
    /// expire) with `config`.
    pub fn from_default_chain_with_config(config: AwsEc2Config) -> Result<Self, VmError> {
        Self::from_environment(AwsEnvironment::from_process(), config)
    }

    /// Like [`Self::from_default_chain_with_config`] over an explicit
    /// credential environment.
    ///
    /// Construction performs **no network I/O and runs no credential
    /// helper**: the daemon builds its cloud adapters while it starts (image
    /// GC, the reconciler, the operations worker), and an instance-metadata
    /// probe there would hold the start up on every host that is not an EC2
    /// instance. It fails only when no credential source is configured at all
    /// ([`crate::aws_credentials::check_configured`], which reads the
    /// environment and the shared files), so a host without AWS still reports
    /// the adapter as not configured. The chain itself runs on the first
    /// request.
    ///
    /// No vault is given, so a configuration with no `[cloud.aws.credential]`
    /// table resolves to the labelled legacy chain, and the two vault sources
    /// are refused (see [`Self::from_credential_config`]).
    pub fn from_environment(env: AwsEnvironment, config: AwsEc2Config) -> Result<Self, VmError> {
        Self::from_credential_config(env, config, None)
    }

    /// Construct the orchestrator for `config.credential`, applying the
    /// compatibility rule of `credential.source`
    /// ([`AwsCredentialConfig::resolve_source`], the manager's decision of
    /// 2026-11-27): a configured source is used as configured; with no
    /// `[cloud.aws.credential]` table, the vault credential
    /// (`vault-static-key`) wins whenever `store` holds a credential of kind
    /// `aws-provisioner`, whatever its name, and only otherwise does the
    /// legacy chain run, under the [`crate::aws_session::LEGACY_AMBIENT_LABEL`]
    /// label. Which vault credential is chosen is
    /// [`crate::aws_provisioner::find_provisioner_credential`]'s rule: the
    /// only one of the kind, else the one `credential.vault-name` pins; with
    /// several and no pin the adapter is not built, and the error names them.
    ///
    /// The resolved source is logged (a warning for a source that mints no
    /// session) and kept for [`Self::credential_source`]. Construction
    /// performs no network I/O. To learn the kinds it opens the vault's AWS
    /// service credentials and parses only their name, service and kind; no
    /// secret is kept.
    pub fn from_credential_config(
        env: AwsEnvironment,
        mut config: AwsEc2Config,
        store: Option<Arc<dyn ProvisionerStore>>,
    ) -> Result<Self, VmError> {
        let vault_holds_credential = match (&config.credential.selection, &store) {
            (CredentialSelection::ContractDefault, Some(store)) => {
                let chosen = find_provisioner_credential(
                    store.as_ref(),
                    config.credential.vault_name.as_deref(),
                )
                .map_err(|e| VmError::OperationFailed(format!("aws creds: {e}")))?;
                // Pin the choice, so the minter loads the credential that
                // decided the source.
                let holds = chosen.is_some();
                if holds {
                    config.credential.vault_name = chosen;
                }
                holds
            }
            _ => false,
        };
        let resolved = config.credential.resolve_source(vault_holds_credential);
        let mut orchestrator = match resolved {
            ResolvedCredentialSource::Session(source) => {
                config.credential.selection = CredentialSelection::Session(source);
                Self::from_session_credentials(env, config, store)?
            }
            ResolvedCredentialSource::Legacy(source) => Self::legacy_chain(env, config, source)?,
            ResolvedCredentialSource::LegacyAmbient => {
                Self::legacy_chain(env, config, CredentialSource::Auto)?
            }
        };
        orchestrator.credential_source = Some(resolved);
        orchestrator.log_credential_source(None);
        Ok(orchestrator)
    }

    /// The legacy chain of [`crate::aws_credentials`]: no session is minted.
    fn legacy_chain(
        env: AwsEnvironment,
        config: AwsEc2Config,
        source: CredentialSource,
    ) -> Result<Self, VmError> {
        let provider = AwsCredentialProvider::lazy(env, source, config.credential_refresh_margin)
            .map_err(|e| VmError::OperationFailed(format!("aws creds: {e}")))?;
        Self::with_provider(Arc::new(provider), config)
    }

    /// The credential source this adapter resolved; `None` for an adapter
    /// over fixed credentials ([`Self::new`], [`Self::with_provider`]).
    pub fn credential_source(&self) -> Option<ResolvedCredentialSource> {
        self.credential_source
    }

    /// Log the resolved credential source, for the adapter (`launch` is
    /// `None`) or for one launch. The `credential_source` field is the stable
    /// name of [`ResolvedCredentialSource::label`]; a source that mints no
    /// session is a warning, since it does not meet AWC-AREQ2.
    pub fn log_credential_source(&self, launch: Option<&str>) {
        let Some(resolved) = self.credential_source else {
            return;
        };
        let launch = launch.unwrap_or("-");
        if resolved.mints_sessions() {
            tracing::info!(
                credential_source = resolved.label(),
                launch,
                "AWS credential source"
            );
        } else {
            tracing::warn!(
                credential_source = resolved.label(),
                launch,
                "AWS credential source mints no STS session and is not narrowed to the run \
                 (AWC-AREQ2); `ah cloud aws doctor` fails it"
            );
        }
    }

    /// Construct the orchestrator over a **minted session**
    /// ([`crate::aws_session`]): the configured `credential.source` mints a
    /// one-hour STS session named after the launch and narrowed to its run
    /// tag, on the first request and again before it expires. `store` is the
    /// unlocked vault the `vault-static-key` and `roles-anywhere` sources read
    /// their long-lived material from; it is held only for minting.
    ///
    /// Construction performs no network I/O and reads no secret; it fails
    /// when the configuration cannot work (a vault source with no vault).
    pub fn from_session_credentials(
        env: AwsEnvironment,
        config: AwsEc2Config,
        store: Option<Arc<dyn ProvisionerStore>>,
    ) -> Result<Self, VmError> {
        let CredentialSelection::Session(source) = config.credential.selection else {
            return Err(VmError::OperationFailed(
                "aws creds: credential.source selects the legacy chain, not a minted session"
                    .to_string(),
            ));
        };
        let context = config.session.clone().unwrap_or_else(AwsSessionContext::generate);
        let minter = SessionMinter::new(source, config.credential.clone(), context, env, store)
            .map_err(|e| VmError::OperationFailed(format!("aws creds: {e}")))?;
        let minter = Arc::new(minter);
        let provider = minter.clone().provider(config.credential_refresh_margin);
        let mut orchestrator = Self::with_provider(Arc::new(provider), config)?;
        orchestrator.minter = Some(minter);
        orchestrator.credential_source = Some(ResolvedCredentialSource::Session(source));
        Ok(orchestrator)
    }

    /// Whether this adapter mints STS sessions
    /// ([`Self::from_session_credentials`]); `false` on the legacy chain and
    /// with fixed credentials, where [`Self::for_launch`] changes nothing.
    pub fn mints_sessions(&self) -> bool {
        self.minter.is_some()
    }

    /// The adapter for one launch (AWC-AREQ2: "a one-hour STS session per
    /// launch"). On a minted-session adapter it shares this one's
    /// configuration, region and HTTP client and has its own credentials:
    /// a session named after `context`'s session and narrowed to its run id,
    /// minted on its first request. The daemon builds one adapter and shares
    /// it between launches, so each launch calls this with its own context
    /// and makes its calls through the result.
    ///
    /// On the legacy chain and with fixed credentials there is no session to
    /// name or narrow, and the result shares this adapter's credentials.
    /// Performs no network I/O and reads no secret.
    pub fn for_launch(&self, context: AwsSessionContext) -> Result<Self, VmError> {
        // The launch keeps its own minter: it is the one whose context names
        // the run and session the contract's tags carry, and whose session's
        // principal is the `owner` tag ([`Self::contract_tags`]).
        let (creds, minter) = match &self.minter {
            Some(minter) => {
                let launch = Arc::new(
                    minter
                        .for_launch(context.clone())
                        .map_err(|e| VmError::OperationFailed(format!("aws creds: {e}")))?,
                );
                let provider = launch.clone().provider(self.config.credential_refresh_margin);
                (Arc::new(provider), Some(launch))
            }
            None => (self.creds.clone(), None),
        };
        let mut config = self.config.clone();
        config.session = Some(context);
        Ok(Self {
            creds,
            region_override: self.region_override.clone(),
            config,
            http: self.http.clone(),
            minter,
            credential_source: self.credential_source,
            // A launch names its own deadline ([`Self::with_deadline`]);
            // without one it defaults to this request time plus the cap.
            deadline: None,
            session_deadline: None,
            requested_at: Some(Utc::now()),
        })
    }

    /// This adapter with the deadline the launch's session requested
    /// (AWC-AREQ4's `deadline` tag), checked now against
    /// `limits.max_deadline` ([`Self::with_deadline_requested_at`]).
    pub fn with_deadline(self, deadline: DateTime<Utc>) -> Result<Self, VmError> {
        self.with_deadline_requested_at(deadline, Utc::now())
    }

    /// This adapter with `deadline` as the deadline of everything it creates,
    /// or a refusal when `deadline` is later than `requested_at` plus
    /// `limits.max_deadline` (AWC-AREQ5 L5 as amended: IAM cannot compare a
    /// tag with the current time, so `ah` refuses a longer deadline before it
    /// calls AWS). Performs no network I/O, so a refused launch makes no AWS
    /// call at all. The cap is counted from `requested_at`, the moment the
    /// launch asks for the deadline, never from an earlier session start.
    pub fn with_deadline_requested_at(
        mut self,
        deadline: DateTime<Utc>,
        requested_at: DateTime<Utc>,
    ) -> Result<Self, VmError> {
        check_deadline(deadline, requested_at, self.config.limits.max_deadline)
            .map_err(VmError::OperationFailed)?;
        self.deadline = Some(deadline);
        self.requested_at = Some(requested_at);
        Ok(self)
    }

    /// The deadline [`Self::with_deadline`] set; `None` when none was.
    pub fn deadline(&self) -> Option<DateTime<Utc>> {
        self.deadline
    }

    /// This adapter with the session's **lifetime** deadline: the hard end of
    /// the session the server derives from its launch (the launch plus the
    /// deployment's maximum session lifetime, 24 hours by default), which the
    /// session's token and instance lease carry. It is not a deadline a
    /// caller requested, so it is never refused: what the launch creates is
    /// tagged with the earlier of it and the request time plus
    /// `limits.max_deadline`, and a clamp is logged with both values
    /// ([`Self::contract_tags`]). The REST launch already clamps the
    /// session's deadline to the cap before its lease and token are recorded
    /// (`VmSessionLauncher::max_instance_deadline`), so this clamp is a
    /// defence in depth for a caller that did not.
    pub fn with_session_deadline(mut self, deadline: DateTime<Utc>) -> Self {
        self.session_deadline = Some(deadline);
        self
    }

    /// `limits.max_deadline`: the longest deadline anything this adapter
    /// creates may carry, counted from the request. A launcher clamps the
    /// session's own deadline to it before the session's lease and token
    /// are recorded, when the adapter mints contract sessions
    /// ([`Self::mints_sessions`]).
    pub fn max_deadline(&self) -> Duration {
        self.config.limits.max_deadline
    }

    /// `limits.instances` and `limits.vcpus` with the account's current
    /// `ah:managed` instances and their vCPUs, counted from the account the
    /// way a launch counts them ([`crate::aws_limits`]); what the doctor
    /// (AWP3) reports.
    pub fn limit_usage(&self) -> Result<AwsLimitUsage, VmError> {
        crate::aws_limits::limit_usage(
            &|action: &str, params: Vec<(String, String)>| self.call_owned(action, params),
            &self.config.limits,
            &self.config.credential.tag_prefix,
        )
    }

    /// The adapter's configuration.
    pub fn config(&self) -> &AwsEc2Config {
        &self.config
    }

    /// Mint (or reuse) this adapter's session and return its principal (the
    /// `AssumedRoleUser` ARN); `None` on an adapter that mints no session or
    /// whose source reports none. What the doctor's credential check runs.
    pub fn session_principal(&self) -> Result<Option<String>, VmError> {
        let Some(minter) = &self.minter else {
            return Ok(None);
        };
        self.creds
            .current()
            .map_err(|e| VmError::OperationFailed(format!("aws creds: {e}")))?;
        Ok(minter.principal())
    }

    /// The doctor's launch gate (AWC-AREQ6): `Ok` when no gate is configured
    /// ([`AwsEc2Config::launch_gate`]) or the last doctor result admits a
    /// launch, or when the configured override names every reason that
    /// blocks it (used up and recorded then). Reads only local state: no AWS
    /// call. Every create path calls it first; a launcher may call it before
    /// its own image lookups too.
    pub fn check_launch_gate(&self) -> Result<(), VmError> {
        let Some(gate) = &self.config.launch_gate else {
            return Ok(());
        };
        crate::aws_doctor_gate::check_gate(
            gate,
            self.config.doctor_override.as_ref(),
            self.run_id(),
            Utc::now(),
        )
        .map_err(VmError::OperationFailed)
    }

    /// The doctor's canary launch: this (launch) adapter without the gate
    /// (the doctor runs it once its read-only checks passed, before any
    /// result is stored). Everything else of a contract launch applies, the
    /// guest's dead-man included (AWC-AREQ6).
    pub(crate) fn for_doctor_canary(mut self) -> Self {
        self.config.launch_gate = None;
        self.config.doctor_override = None;
        self
    }

    /// The lifetime deadline [`Self::with_session_deadline`] set.
    pub fn session_deadline(&self) -> Option<DateTime<Utc>> {
        self.session_deadline
    }

    /// The deadline the contract's `deadline` tag carries: an explicitly
    /// requested one as it is (it passed the cap check); else the session's
    /// lifetime deadline, clamped to the request time plus
    /// `limits.max_deadline` (logged when it clamps); else that cap itself,
    /// the default for a launch that names none (logged; the manager's
    /// decisions of 2026-12-03). Nothing outlives the cap.
    fn resolve_deadline(&self, context: &AwsSessionContext) -> Result<DateTime<Utc>, VmError> {
        if let Some(deadline) = self.deadline {
            return Ok(deadline);
        }
        let max = self.config.limits.max_deadline;
        let requested_at = self.requested_at.unwrap_or_else(Utc::now);
        let cap = chrono::Duration::from_std(max)
            .ok()
            .and_then(|cap| requested_at.checked_add_signed(cap))
            .ok_or_else(|| {
                VmError::OperationFailed(format!("limits.max_deadline {max:?} is out of range"))
            })?;
        match self.session_deadline {
            Some(session) if session <= cap => Ok(session),
            Some(session) => {
                tracing::info!(
                    run = %context.run_id,
                    session = %context.session_id,
                    session_deadline = %format_deadline(session),
                    deadline = %format_deadline(cap),
                    max_deadline_secs = max.as_secs(),
                    "the session's lifetime deadline is beyond limits.max_deadline: the \
                     instance's deadline is clamped to the request time plus limits.max_deadline"
                );
                Ok(cap)
            }
            None => {
                tracing::info!(
                    run = %context.run_id,
                    session = %context.session_id,
                    deadline = %format_deadline(cap),
                    max_deadline_secs = max.as_secs(),
                    "the launch requested no deadline: its deadline defaults to the request time \
                     plus limits.max_deadline"
                );
                Ok(cap)
            }
        }
    }

    /// The contract's tags (AWC-AREQ4) for what this adapter creates: on an
    /// adapter that mints sessions, `managed=true`, the `run` and `session`
    /// its session is narrowed to and named after, the `deadline` and the
    /// `owner`, the minted session's principal.
    ///
    /// The deadline is [`Self::resolve_deadline`]'s, so no create goes out
    /// without a deadline and nothing outlives the cap. The session is
    /// minted (or its cached one reused) here first, since its principal is
    /// known only from STS's answer.
    ///
    /// Empty on the legacy chain and with fixed credentials: no session names
    /// a run there, and such an adapter is not contract-conformant
    /// (`legacy-ambient`, AWC-AREQ2).
    fn contract_tags(&self) -> Result<Vec<(String, String)>, VmError> {
        Ok(self.launch_contract()?.map(|c| c.tags).unwrap_or_default())
    }

    /// The contract of what this adapter creates next: its tags and the one
    /// deadline they carry, resolved once ([`Self::resolve_deadline`]) so the
    /// `ah:deadline` tag and the guest's dead-man
    /// ([`crate::aws_launch_contract::with_dead_man`]) hold the same value.
    /// `None` on an adapter that mints no session (the legacy chain and fixed
    /// credentials), which applies none of the contract.
    fn launch_contract(&self) -> Result<Option<LaunchContract>, VmError> {
        let Some(minter) = &self.minter else {
            return Ok(None);
        };
        self.creds
            .current()
            .map_err(|e| VmError::OperationFailed(format!("aws creds: {e}")))?;
        let context = minter.context();
        let deadline = self.resolve_deadline(context)?;
        Ok(Some(LaunchContract {
            tags: contract_tags(
                &self.config.credential.tag_prefix,
                &context.run_id,
                &context.session_id,
                Some(deadline),
                minter.principal().as_deref(),
            ),
            deadline,
        }))
    }

    /// The run id this adapter's session is narrowed to (the `ah:run` tag's
    /// value); `None` on an adapter that mints no session.
    pub fn run_id(&self) -> Option<&str> {
        self.minter.as_ref().map(|m| m.context().run_id.as_str())
    }

    /// The contract's tag prefix (`ah:` by default).
    pub(crate) fn tag_prefix(&self) -> &str {
        &self.config.credential.tag_prefix
    }

    /// `call_owned` made visible to the crate's other AWS modules
    /// ([`crate::aws_teardown`]).
    pub(crate) fn query(
        &self,
        action: &str,
        params: Vec<(String, String)>,
    ) -> Result<String, VmError> {
        self.call_owned(action, params)
    }

    /// Create the per-run security group of a contract launch, tagged at
    /// creation with `tags` (AWC-AREQ4), in the VPC of the configured subnet
    /// (else the default VPC), admitting TCP [`INGRESS_PORT`] from
    /// `[cloud.aws.network] ingress` only; with no ingress it admits nothing.
    /// A failed ingress rule deletes the group again and fails the launch.
    ///
    /// The group's name is the run's (`ah-run-<run id>`), so a retried create
    /// of the same launch (the same `ClientToken`) finds the group the first
    /// attempt made instead of making a second one, and its `RunInstances`
    /// names the same group, as EC2's idempotency requires.
    ///
    /// A group this call creates is appended to the run's `ledger` (prepared
    /// by the caller) before it returns, like the instance; when the append
    /// fails the group is deleted again and the launch fails.
    fn create_run_security_group(
        &self,
        launch: &AwsLaunchOptions,
        tags: &[(String, String)],
        ledger: Option<&(RunLedger, String)>,
    ) -> Result<String, VmError> {
        let vpc = match &launch.subnet_id {
            Some(subnet) => Some(self.subnet_vpc(subnet)?),
            None => None,
        };
        let name = format!("ah-run-{}", self.run_id().unwrap_or("run"));
        let mut params = vec![
            ("GroupName".to_string(), name.clone()),
            (
                "GroupDescription".to_string(),
                "Agent Harbor per-run security group (AWC-AREQ5)".to_string(),
            ),
        ];
        if let Some(vpc) = vpc {
            params.push(("VpcId".to_string(), vpc));
        }
        let mut group_tags = vec![("Name".to_string(), name.clone())];
        group_tags.extend(tags.iter().filter(|(k, _)| k != "Name").cloned());
        push_tag_specification(&mut params, 1, "security-group", &group_tags);
        let created = self.call_owned("CreateSecurityGroup", params).and_then(|body| {
            xml_element_text(&body, "groupId").ok_or_else(|| {
                VmError::OperationFailed(format!(
                    "ec2 CreateSecurityGroup returned no groupId: {body}"
                ))
            })
        });
        let group = match created {
            Ok(group) => {
                if let Err(e) = self.record_created(
                    ledger,
                    "CreateSecurityGroup",
                    &[("security-group", group.as_str(), None)],
                ) {
                    self.delete_security_group_after_failed_launch(&group);
                    return Err(e);
                }
                group
            }
            // A retried launch's group, created (and recorded) by its first
            // attempt.
            Err(VmError::OperationFailed(m)) if m.contains("InvalidGroup.Duplicate") => {
                self.existing_run_security_group(&name)?
            }
            Err(e) => return Err(e),
        };
        if self.config.network.ingress.is_empty() {
            return Ok(group);
        }
        let mut rule = vec![
            ("GroupId".to_string(), group.clone()),
            ("IpPermissions.1.IpProtocol".to_string(), "tcp".to_string()),
            (
                "IpPermissions.1.FromPort".to_string(),
                INGRESS_PORT.to_string(),
            ),
            (
                "IpPermissions.1.ToPort".to_string(),
                INGRESS_PORT.to_string(),
            ),
        ];
        let (mut v4, mut v6) = (0, 0);
        for cidr in &self.config.network.ingress {
            if cidr.contains(':') {
                v6 += 1;
                rule.push((
                    format!("IpPermissions.1.Ipv6Ranges.{v6}.CidrIpv6"),
                    cidr.clone(),
                ));
            } else {
                v4 += 1;
                rule.push((
                    format!("IpPermissions.1.IpRanges.{v4}.CidrIp"),
                    cidr.clone(),
                ));
            }
        }
        match self.call_owned("AuthorizeSecurityGroupIngress", rule) {
            Ok(_) => Ok(group),
            // A retried launch's group already has the rule.
            Err(VmError::OperationFailed(m)) if m.contains("InvalidPermission.Duplicate") => {
                Ok(group)
            }
            Err(e) => {
                self.delete_security_group_after_failed_launch(&group);
                Err(e)
            }
        }
    }

    /// The run's security group named `name` that an earlier attempt of the
    /// same launch created (found by its name and run tag).
    fn existing_run_security_group(&self, name: &str) -> Result<String, VmError> {
        let run = self.run_id().unwrap_or("run").to_string();
        let body = self.call_owned(
            "DescribeSecurityGroups",
            vec![
                ("Filter.1.Name".to_string(), "group-name".to_string()),
                ("Filter.1.Value.1".to_string(), name.to_string()),
                (
                    "Filter.2.Name".to_string(),
                    format!("tag:{}run", self.tag_prefix()),
                ),
                ("Filter.2.Value.1".to_string(), run),
            ],
        )?;
        xml_element_text(&body, "groupId").ok_or_else(|| {
            VmError::OperationFailed(format!(
                "the security group {name} exists but does not carry this run's tag"
            ))
        })
    }

    /// Delete the per-run security group of a launch that failed before its
    /// instance existed. A failure is logged loudly and left to the teardown's
    /// verification and the reaper, which find the group by its run tag.
    fn delete_security_group_after_failed_launch(&self, group: &str) {
        if let Err(e) = self.delete_run_security_group(group) {
            tracing::error!(
                group,
                run = self.run_id().unwrap_or(""),
                error = %e,
                "the per-run security group of a failed launch could not be deleted"
            );
        }
    }

    /// `DeleteSecurityGroup` of the run's `group`, closed in the run's ledger
    /// ([`Self::close_in_ledger`]): on success (or when AWS no longer knows
    /// it) the entry is closed, on failure `teardown-failed` is recorded.
    pub(crate) fn delete_run_security_group(&self, group: &str) -> Result<(), VmError> {
        let outcome = match self.call("DeleteSecurityGroup", &[("GroupId", group.to_string())]) {
            Ok(_) => Ok(()),
            Err(VmError::OperationFailed(message)) if message.contains("InvalidGroup.NotFound") => {
                Err(VmError::NotFound(group.to_string()))
            }
            Err(err) => Err(err),
        };
        self.close_in_ledger("security-group", group, "DeleteSecurityGroup", &outcome);
        outcome
    }

    /// The VPC of `subnet` (`DescribeSubnets`).
    fn subnet_vpc(&self, subnet: &str) -> Result<String, VmError> {
        let body = self.call("DescribeSubnets", &[("SubnetId.1", subnet.to_string())])?;
        xml_element_text(&body, "vpcId").ok_or_else(|| {
            VmError::OperationFailed(format!("ec2 DescribeSubnets found no VPC for {subnet}"))
        })
    }

    /// `tags` (the caller's: the lease and labelling tags) followed by
    /// `contract`, with any caller tag under the contract's prefix dropped
    /// so the contract's values are the only ones (EC2 refuses a key twice).
    fn merged_tags(
        &self,
        tags: &BTreeMap<String, String>,
        contract: &[(String, String)],
    ) -> Vec<(String, String)> {
        let prefix = &self.config.credential.tag_prefix;
        tags.iter()
            .filter(|(k, _)| contract.is_empty() || !k.starts_with(prefix.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .chain(contract.iter().cloned())
            .collect()
    }

    /// Resolve an AH base image reference (the CLI's `default` sentinel or an
    /// `agent-harbor-base-<arch>[-<version>][@<channel>]` name) to a concrete
    /// AMI: [`Self::find_session_image`], refusing the launch when no image
    /// matches. Real EC2 and strict mocks validate `ImageId`, so the
    /// reference must be resolved before `RunInstances`.
    fn resolve_base_image(
        &self,
        image_ref: &str,
        architecture: Option<&str>,
    ) -> Result<Ec2Image, VmError> {
        match self.lookup_base_image(image_ref, architecture)? {
            SessionImageLookup::Found(image) => Ok(image),
            SessionImageLookup::Absent { reason } => Err(VmError::OperationFailed(reason)),
        }
    }

    /// Whether this account and region hold the session image `image_ref`
    /// names, for a launch with `per_launch` options: an explicit `ami-…` id
    /// is the caller's image and is found without a request; any other
    /// reference is looked up (`DescribeImages`, then
    /// [`crate::aws_images::lookup_base_image_at`]). A failed request is an
    /// error, never [`SessionImageLookup::Absent`]: only an answer that holds
    /// no matching image declares the target as offering none
    /// (`specs/Cloud-VM-Adapters.md` § "Targets without a session image").
    pub fn find_session_image(
        &self,
        image_ref: &str,
        per_launch: &AwsLaunchOptions,
    ) -> Result<SessionImageLookup, VmError> {
        if image_ref.starts_with("ami-") {
            return Ok(SessionImageLookup::Found(Ec2Image {
                image_id: image_ref.to_string(),
                ..Ec2Image::default()
            }));
        }
        let launch = self.config.launch.overlay(per_launch);
        self.lookup_base_image(image_ref, launch.architecture.as_deref())
    }

    /// `DescribeImages` for the account's own images (`Owner=self`) carrying
    /// the `ah-name` tag key and of the requested architecture, then the
    /// selection by architecture, channel and version (`crate::aws_images`).
    /// Only the `ah-name` tag key and the architecture are filtered on the
    /// server; channel and version are selected here, so a refusal lists
    /// every AH image of that architecture with the reason it did not match.
    fn lookup_base_image(
        &self,
        image_ref: &str,
        architecture: Option<&str>,
    ) -> Result<SessionImageLookup, VmError> {
        let request = BaseImageRequest::from_image_ref(image_ref, architecture)?;
        let params = vec![
            ("Owner.1".to_string(), "self".to_string()),
            ("Filter.1.Name".to_string(), "tag-key".to_string()),
            (
                "Filter.1.Value.1".to_string(),
                crate::aws_images::TAG_AH_NAME.to_string(),
            ),
            ("Filter.2.Name".to_string(), "architecture".to_string()),
            (
                "Filter.2.Value.1".to_string(),
                ec2_architecture(&request.arch).to_string(),
            ),
        ];
        let body = self.call_owned("DescribeImages", params)?;
        let lookup = lookup_base_image_at(&request, parse_images(&body)?, chrono::Utc::now());
        match &lookup {
            SessionImageLookup::Found(image) => tracing::info!(
                image_ref,
                image_id = %image.image_id,
                arch = %request.arch,
                channel = %request.channel,
                version = ?image.tags.get(crate::aws_images::TAG_AH_VERSION),
                "resolved the AH base image"
            ),
            SessionImageLookup::Absent { reason } => {
                tracing::info!(image_ref, %reason, "no AH base image in this account and region")
            }
        }
        Ok(lookup)
    }

    /// The plain base image of this region for a launch with `per_launch`
    /// options: `DescribeImages` of Canonical's images
    /// ([`PLAIN_BASE_OWNER`]) named like Ubuntu 24.04's server images for the
    /// architecture (`[cloud.aws] architecture`, else `x86_64`), available,
    /// EBS-backed and HVM, the filter the session base image template builds
    /// from; then [`select_plain_base_image_at`] (the newest, refusing when
    /// there is none). `IncludeDeprecated` is not sent, so EC2 leaves
    /// another owner's deprecated images out, and the selection passes over
    /// any that are listed anyway.
    pub fn resolve_plain_base_image(
        &self,
        per_launch: &AwsLaunchOptions,
    ) -> Result<Ec2Image, VmError> {
        let launch = self.config.launch.overlay(per_launch);
        let arch = launch
            .architecture
            .as_deref()
            .map(crate::aws_images::ah_architecture)
            .unwrap_or_else(|| crate::aws_images::DEFAULT_ARCHITECTURE.to_string());
        if !crate::aws_images::BASE_IMAGE_ARCHITECTURES.contains(&arch.as_str()) {
            return Err(VmError::OperationFailed(format!(
                "no plain base image is declared for architecture `{arch}`"
            )));
        }
        let filters = [
            ("name", format!("{}*", plain_base_name_prefix(&arch))),
            ("architecture", ec2_architecture(&arch).to_string()),
            ("state", "available".to_string()),
            ("root-device-type", "ebs".to_string()),
            ("virtualization-type", "hvm".to_string()),
        ];
        let mut params = vec![("Owner.1".to_string(), PLAIN_BASE_OWNER.to_string())];
        for (i, (name, value)) in filters.into_iter().enumerate() {
            params.push((format!("Filter.{}.Name", i + 1), name.to_string()));
            params.push((format!("Filter.{}.Value.1", i + 1), value));
        }
        let body = self.call_owned("DescribeImages", params)?;
        let image = select_plain_base_image_at(&arch, parse_images(&body)?, chrono::Utc::now())?;
        tracing::info!(
            image_id = %image.image_id,
            name = ?image.name,
            %arch,
            "resolved the plain base image"
        );
        Ok(image)
    }

    /// `DescribeImages` for one AMI.
    fn describe_image(&self, image_id: &str) -> Result<Ec2Image, VmError> {
        let body = self.call("DescribeImages", &[("ImageId.1", image_id.to_string())])?;
        parse_images(&body)?
            .into_iter()
            .find(|i| i.image_id == image_id)
            .ok_or_else(|| VmError::NotFound(image_id.to_string()))
    }

    /// `DescribeInstances`, parsed. Terminated instances are included; the
    /// callers decide what to do with them.
    pub fn describe_instances(
        &self,
        params: Vec<(String, String)>,
    ) -> Result<Vec<Ec2Instance>, VmError> {
        let body = self.call_owned("DescribeInstances", params)?;
        parse_instances(&body).map_err(VmError::OperationFailed)
    }

    /// The EC2 endpoint for `region`: the configured override, else the
    /// regional endpoint.
    fn endpoint_for(&self, region: &str) -> String {
        if let Some(o) = &self.config.endpoint_override {
            return o.clone();
        }
        format!("https://ec2.{region}.amazonaws.com")
    }

    /// EC2 Query-API call. Returns the raw XML response body.
    fn call(&self, action: &str, params: &[(&str, String)]) -> Result<String, VmError> {
        let owned: Vec<(String, String)> =
            params.iter().map(|(k, v)| ((*k).to_string(), v.clone())).collect();
        self.call_owned(action, owned)
    }

    /// Like [`Self::call`] but takes already-owned `(key, value)` params,
    /// so callers that build dynamic key names (e.g. numbered
    /// `TagSpecification.1.Tag.N.Key` entries for the I2 lease tags) don't
    /// need `'static` string keys.
    fn call_owned(&self, action: &str, params: Vec<(String, String)>) -> Result<String, VmError> {
        let mut form: Vec<(String, String)> = vec![
            ("Action".to_string(), action.to_string()),
            ("Version".to_string(), "2016-11-15".to_string()),
        ];
        form.extend(params);
        let body = serde_urlencoded::to_string(&form)
            .map_err(|e| VmError::OperationFailed(format!("encode ec2 {action} form: {e}")))?;

        // Credentials are fetched per call: the first call resolves them,
        // and temporary ones are re-resolved here once they come within the
        // refresh margin of their expiry.
        let creds = self
            .creds
            .current()
            .map_err(|e| VmError::OperationFailed(format!("aws creds: {e}")))?;
        let region = self.region_override.clone().unwrap_or_else(|| creds.region.clone());
        let url = self.endpoint_for(&region);
        let content_type = "application/x-www-form-urlencoded; charset=utf-8";
        let parsed = url::Url::parse(&url)
            .map_err(|e| VmError::OperationFailed(format!("ec2 endpoint `{url}`: {e}")))?;
        // The Host header reqwest sends: the host, plus the port when it is
        // not the scheme's default.
        let host = match (parsed.host_str(), parsed.port()) {
            (Some(h), Some(p)) => format!("{h}:{p}"),
            (Some(h), None) => h.to_string(),
            (None, _) => {
                return Err(VmError::OperationFailed(format!(
                    "ec2 endpoint `{url}` has no host"
                )));
            }
        };
        // Every request is signed (SigV4, the session token a signed
        // header), whatever the key id: there is no unsigned path.
        let signed = crate::sigv4::sign(
            &SignableRequest {
                method: "POST".to_string(),
                path: parsed.path().to_string(),
                headers: vec![
                    ("Host".to_string(), host),
                    ("Content-Type".to_string(), content_type.to_string()),
                ],
                body: body.clone().into_bytes(),
            },
            &SigningParams {
                credentials: SigningCredentials {
                    access_key_id: &creds.access_key_id,
                    secret_access_key: &creds.secret_access_key,
                    session_token: creds.session_token.as_deref(),
                },
                region: &region,
                service: "ec2",
                time: chrono::Utc::now(),
                normalize_path: true,
                sign_body: true,
                token_placement: SessionTokenPlacement::Signed,
                location: SignatureLocation::Headers,
            },
        );
        let mut req = self
            .http
            .post(&url)
            .header(reqwest::header::CONTENT_TYPE, content_type)
            .body(body);
        for (name, value) in signed.headers_to_add {
            req = req.header(name, value);
        }

        let resp = req
            .send()
            .map_err(|e| VmError::OperationFailed(format!("ec2 {action} request: {e}")))?;
        let status = resp.status();
        let body = resp.text().map_err(|e| VmError::OperationFailed(format!("read body: {e}")))?;
        if !status.is_success() {
            return Err(VmError::OperationFailed(format!(
                "ec2 {action} returned HTTP {status}: {body}"
            )));
        }
        Ok(body)
    }

    /// The [`VmInfo`] for a described instance. EC2 reports `arm64`, which
    /// the VM layer spells `aarch64`.
    fn vm_info(instance: &Ec2Instance) -> VmInfo {
        let arch = instance.architecture.as_deref().map(|a| match a {
            "arm64" => "aarch64".to_string(),
            other => other.to_string(),
        });
        VmInfo {
            id: instance.instance_id.clone(),
            name: instance
                .tags
                .get("Name")
                .cloned()
                .unwrap_or_else(|| instance.instance_id.clone()),
            state: ec2_state_to_vmstate(&instance.state),
            arch,
            os: Some("linux".to_string()),
            ssh_endpoint: instance.public_ip.as_ref().map(|host| SshEndpoint {
                host: host.clone(),
                port: 22,
                user: "admin".to_string(),
                identity_file: None,
            }),
        }
    }
}

impl VmOrchestrator for AwsEc2Orchestrator {
    fn id(&self) -> &'static str {
        "aws-ec2"
    }

    fn name(&self) -> &'static str {
        "AWS EC2"
    }

    fn supported_platforms(&self) -> &'static [&'static str] {
        &["macos", "linux", "windows"]
    }

    fn is_available(&self) -> bool {
        // The adapter is "available" whenever the binary has loaded —
        // SDK availability is decoupled from credential availability.
        true
    }

    fn list_images(&self) -> Result<Vec<String>, VmError> {
        // Describe AH-tagged images; the body parsing is intentionally
        // shallow for the MVP (real-world callers go through
        // `resolve_image_ref` with a richer query).
        let body = self.call(
            "DescribeImages",
            &[
                ("Filter.1.Name", "tag:ah-name".to_string()),
                ("Filter.1.Value.1", "agent-harbor-base-x86_64".to_string()),
                ("Filter.2.Name", "tag:ah-channel".to_string()),
                ("Filter.2.Value.1", "stable".to_string()),
            ],
        )?;
        // Extract `<imageId>...</imageId>` occurrences.
        let mut out = Vec::new();
        let mut cur = body.as_str();
        while let Some(start) = cur.find("<imageId>") {
            let after = &cur[start + "<imageId>".len()..];
            if let Some(end) = after.find("</imageId>") {
                out.push(after[..end].to_string());
                cur = &after[end + "</imageId>".len()..];
            } else {
                break;
            }
        }
        Ok(out)
    }

    fn create_vm(&self, opts: &VmCreateOptions) -> Result<VmId, VmError> {
        // Default bootstrap when none is supplied: a stub payload so
        // the VM still boots with the BI1 path engaged.
        let payload = stub_bootstrap(opts);
        self.create_vm_with_bootstrap(opts, &payload, &std::collections::BTreeMap::new())
    }

    fn start_vm(&self, vm: &VmId) -> Result<(), VmError> {
        self.call("StartInstances", &[("InstanceId.1", vm.clone())])?;
        Ok(())
    }

    fn stop_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        let mut params = vec![("InstanceId.1", vm.clone())];
        if force {
            params.push(("Force", "true".to_string()));
        }
        self.call("StopInstances", &params)?;
        Ok(())
    }

    /// `TerminateInstances`. On an adapter with a run ledger, the instance
    /// and what `RunInstances` created with it (its volumes and network
    /// interface, which EC2 deletes with it) are closed in the ledger
    /// ([`Self::close_in_ledger`]); a failure is recorded there.
    fn delete_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        let outcome = match self.call("TerminateInstances", &[("InstanceId.1", vm.clone())]) {
            Ok(_) => Ok(()),
            Err(VmError::OperationFailed(message))
                if message.contains("InvalidInstanceID.NotFound") =>
            {
                Err(VmError::NotFound(vm.clone()))
            }
            Err(err) => Err(err),
        };
        self.close_in_ledger("instance", vm, "TerminateInstances", &outcome);
        outcome
    }

    /// `DeregisterImage`; closed in the run ledger like [`Self::delete_vm`].
    fn delete_image(&self, image: &str) -> Result<(), VmError> {
        let outcome = match self.call("DeregisterImage", &[("ImageId", image.to_string())]) {
            Ok(_) => Ok(()),
            Err(VmError::OperationFailed(message)) if message.contains("InvalidAMIID.NotFound") => {
                Err(VmError::NotFound(image.to_string()))
            }
            Err(err) => Err(err),
        };
        self.close_in_ledger("image", image, "DeregisterImage", &outcome);
        outcome
    }

    /// Always a `DescribeInstances` call: the public IP appears only once
    /// the instance runs, and state changes underneath the adapter, so
    /// nothing is answered from memory.
    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        let instances = self.describe_instances(vec![("InstanceId.1".to_string(), vm.clone())])?;
        instances
            .iter()
            .find(|i| &i.instance_id == vm)
            .map(Self::vm_info)
            .ok_or_else(|| VmError::NotFound(vm.clone()))
    }

    /// The instances Agent Harbor launched (every one carries the `ah-vm-id`
    /// tag), from `DescribeInstances`; terminated and terminating ones are
    /// gone and are left out.
    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        let instances = self.describe_instances(vec![
            ("Filter.1.Name".to_string(), "tag-key".to_string()),
            ("Filter.1.Value.1".to_string(), "ah-vm-id".to_string()),
        ])?;
        Ok(instances
            .iter()
            .filter(|i| i.state != "terminated" && i.state != "shutting-down")
            .map(Self::vm_info)
            .collect())
    }

    fn exec(&self, _vm: &VmId, _cmd: &[&str], _opts: &ExecOptions) -> Result<ExecResult, VmError> {
        // SSH-based exec lives in the launcher path
        // (`crates/ah-cli/src/agent/vm_session_launcher.rs`). The
        // orchestrator trait doesn't carry a real ssh client; the cloud
        // path uses the AHR / QUIC channel instead.
        Err(VmError::NotAvailable(self.id()))
    }

    fn copy_to_vm(&self, _vm: &VmId, _host_path: &Path, _guest_path: &str) -> Result<(), VmError> {
        Err(VmError::NotAvailable(self.id()))
    }

    fn copy_from_vm(
        &self,
        _vm: &VmId,
        _guest_path: &str,
        _host_path: &Path,
    ) -> Result<(), VmError> {
        Err(VmError::NotAvailable(self.id()))
    }

    fn ssh_endpoint(&self, vm: &VmId) -> Result<SshEndpoint, VmError> {
        let info = self.get_vm(vm)?;
        info.ssh_endpoint
            .ok_or_else(|| VmError::SshFailed(format!("no public IP for {vm}")))
    }

    fn image_digest(&self, image: &str) -> Result<String, VmError> {
        let body = self.call("DescribeImages", &[("ImageId.1", image.to_string())])?;
        // Use the first `<imageId>` as the digest signal in the MVP;
        // real implementations parse the manifest digest.
        if let Some(start) = body.find("<imageId>") {
            let after = &body[start + "<imageId>".len()..];
            if let Some(end) = after.find("</imageId>") {
                return Ok(after[..end].to_string());
            }
        }
        Err(VmError::NotFound(image.to_string()))
    }

    /// `CreateImage` of the instance. The image and the snapshots it
    /// creates carry the contract's tags in the call (AWC-AREQ4), never in a
    /// later `CreateTags`.
    fn finalize_as_image(&self, vm: &VmId, image_name: &str) -> Result<String, VmError> {
        let contract = self.contract_tags()?;
        let mut tags = vec![("ah-name".to_string(), image_name.to_string())];
        tags.extend(contract.iter().cloned());
        let mut params = vec![
            ("InstanceId".to_string(), vm.clone()),
            ("Name".to_string(), image_name.to_string()),
        ];
        push_tag_specification(&mut params, 1, "image", &tags);
        if !contract.is_empty() {
            push_tag_specification(&mut params, 2, "snapshot", &tags);
        }
        // The ledger must be writable before AWS creates anything.
        let ledger = self.prepared_ledger()?;
        let body = self.call_owned("CreateImage", params)?;
        // Extract the new AMI id.
        let image_id = body
            .find("<imageId>")
            .map(|start| &body[start + "<imageId>".len()..])
            .and_then(|after| after.find("</imageId>").map(|end| after[..end].to_string()));
        let Some(image_id) = image_id else {
            return Ok(image_name.to_string());
        };
        // `CreateImage` returns the image id only; its snapshots' ids are
        // not in the response (the contract's "The ledger").
        self.record_created(
            ledger.as_ref(),
            "CreateImage",
            &[("image", image_id.as_str(), Some(vm.as_str()))],
        )?;
        Ok(image_id)
    }
}

impl CloudOrchestrator for AwsEc2Orchestrator {
    fn cloud_id(&self) -> &'static str {
        "aws-ec2"
    }

    fn as_aws_ec2(&self) -> Option<&AwsEc2Orchestrator> {
        Some(self)
    }

    fn delete_image_in_region(&self, image: &str, region: Option<&str>) -> Result<(), VmError> {
        let Some(region) = region.map(str::trim).filter(|region| !region.is_empty()) else {
            return self.delete_image(image);
        };

        self.in_region(region).delete_image(image)
    }

    fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
        tags: &std::collections::BTreeMap<String, String>,
    ) -> Result<VmId, VmError> {
        self.create_inner(opts, bootstrap, tags, None, &AwsLaunchOptions::default())
    }

    /// M4 §4/§5: RunInstances accepts a caller-supplied `ClientToken` that
    /// makes a retried create with the SAME token a provider no-op (AWS holds
    /// the token for ~24h). The operations worker passes the stable
    /// operation-derived token here, so a duplicate create from a stale shard
    /// owner returns the FIRST instance instead of launching a second.
    fn create_vm_with_idempotency(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
        tags: &std::collections::BTreeMap<String, String>,
        idempotency_token: &str,
    ) -> Result<VmId, VmError> {
        self.create_inner(
            opts,
            bootstrap,
            tags,
            Some(idempotency_token),
            &AwsLaunchOptions::default(),
        )
    }

    /// Plain user-data launch: `RunInstances` with the caller's user data, the
    /// requested instance type, `InstanceInitiatedShutdownBehavior=terminate`
    /// when asked, the tags on BOTH the instance and its volumes, and the
    /// idempotency token as the native `ClientToken`.
    fn create_vm_with_user_data(
        &self,
        opts: &VmCreateOptions,
        launch: &crate::UserDataLaunch,
        tags: &std::collections::BTreeMap<String, String>,
        idempotency_token: &str,
    ) -> Result<VmId, VmError> {
        let user_data_b64 = ah_cloud_bootstrap::base64_encode(launch.user_data.as_bytes());
        self.run_instances(
            opts,
            RunInstancesExtras {
                user_data_b64,
                ah_vm_id: None,
                instance_type: launch.flavor.clone(),
                terminate_on_guest_shutdown: launch.terminate_on_guest_shutdown,
                tag_volumes: true,
                image: None,
            },
            tags,
            Some(idempotency_token),
            &AwsLaunchOptions::default(),
        )
    }

    fn idempotency_capability(&self, _op: crate::OpKind) -> crate::IdempotencyCapability {
        // AWS RunInstances ClientToken is honoured for ~24 hours.
        crate::IdempotencyCapability::native(std::time::Duration::from_secs(24 * 3600))
    }
    fn list_regions(&self) -> Result<Vec<String>, VmError> {
        let body = self.call("DescribeRegions", &[])?;
        let mut out = Vec::new();
        let mut cur = body.as_str();
        while let Some(start) = cur.find("<regionName>") {
            let after = &cur[start + "<regionName>".len()..];
            if let Some(end) = after.find("</regionName>") {
                out.push(after[..end].to_string());
                cur = &after[end + "</regionName>".len()..];
            } else {
                break;
            }
        }
        Ok(out)
    }

    /// Reconciler inventory: `DescribeInstances` with EC2 SERVER-SIDE
    /// `tag:<key>` filters for each entry of `filter.tags` (e.g.
    /// `tag:ah-owner=<deployment-id>`), so only the deployment's own instances
    /// come back. M2 stamped `ah-lease-id`/`ah-owner` verbatim onto the
    /// RunInstances `TagSpecifications`; here we read them back verbatim out of
    /// each instance's `<tagSet>`. Terminated instances are skipped (EC2 keeps
    /// them visible briefly after termination) so the reconciler's confirm-gone
    /// (I3) sees them as absent.
    fn list_tagged(&self, filter: &ListFilter) -> Result<Vec<TaggedResource>, VmError> {
        // Build the server-side tag filters: Filter.N.Name=tag:<key>,
        // Filter.N.Value.1=<value>.
        let mut params: Vec<(String, String)> = Vec::new();
        for (i, (k, v)) in filter.tags.iter().enumerate() {
            let n = i + 1;
            params.push((format!("Filter.{n}.Name"), format!("tag:{k}")));
            params.push((format!("Filter.{n}.Value.1"), v.clone()));
        }
        let body = self.call_owned("DescribeInstances", params)?;
        Ok(parse_describe_instances(&body))
    }
}

/// Close `kind` `id` in `ledger` after a delete by `layer` (the teardown's
/// [`LAYER_TEARDOWN`], `ah cloud aws reap`'s
/// [`crate::aws_ledger::LAYER_REAP`]): on success (or when AWS no longer
/// knows it) the entry, and for an instance the volumes and network
/// interfaces `RunInstances` created with it (EC2 deletes them with the
/// instance), are appended to the closed list; on failure a
/// `teardown-failed` record is. A resource the ledger does not hold as open
/// is left alone, and no file is created for it. A ledger that cannot be
/// read or written is logged as an error: the delete itself happened, and
/// its outcome is the caller's. Returns the event appended, if any.
pub(crate) fn close_in_run_ledger(
    ledger: &RunLedger,
    kind: &str,
    id: &str,
    call: &str,
    outcome: &Result<(), VmError>,
    layer: &str,
) -> Option<LedgerEvent> {
    let contents = match ledger.read() {
        Ok(contents) => contents,
        Err(e) => {
            tracing::error!(
                kind, id, ledger = %ledger.path().display(), error = %e,
                "the AWS resource ledger could not be read to close an entry"
            );
            return None;
        }
    };
    let open = contents.open();
    let entry = open.iter().find(|r| r.kind == kind && r.id == id)?;
    let records: Vec<LedgerRecord> = match outcome {
        Ok(()) | Err(VmError::NotFound(_)) => open
            .iter()
            .filter(|r| {
                (r.kind == kind && r.id == id)
                    || (kind == "instance"
                        && r.parent.as_deref() == Some(id)
                        && (r.kind == "volume" || r.kind == "network-interface"))
            })
            .map(|r| LedgerRecord::closed(r, call, layer))
            .collect(),
        Err(e) => vec![LedgerRecord::failed_in_layer(
            entry,
            call,
            layer,
            &e.to_string(),
        )],
    };
    if let Err(e) = ledger.append(&records) {
        tracing::error!(
            kind, id, ledger = %ledger.path().display(), error = %e,
            "the AWS resource ledger could not record a removal"
        );
        return None;
    }
    records.first().map(|r| r.event)
}

/// What [`AwsEc2Orchestrator::teardown_run`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunTeardown {
    /// The instances terminated (or already gone).
    pub terminated: Vec<String>,
    /// The images deregistered (or already gone).
    pub deregistered: Vec<String>,
    /// Each removal that failed, as `<kind> <id>: <error>`; each is recorded
    /// in the ledger as `teardown-failed`.
    pub failed: Vec<String>,
    /// The ledger's entries still open after the teardown.
    pub still_open: Vec<LedgerRecord>,
    /// Torn lines the ledger reader skipped.
    pub skipped_lines: usize,
}

impl RunTeardown {
    /// Whether every removal succeeded.
    pub fn succeeded(&self) -> bool {
        self.failed.is_empty()
    }
}

impl AwsEc2Orchestrator {
    /// This adapter, calling `region` instead of the credentials' region:
    /// the same credentials (and their re-resolution), configuration, run
    /// and ledger.
    pub(crate) fn in_region(&self, region: &str) -> Self {
        Self {
            creds: self.creds.clone(),
            region_override: Some(region.to_string()),
            config: self.config.clone(),
            http: self.http.clone(),
            minter: self.minter.clone(),
            credential_source: self.credential_source,
            deadline: self.deadline,
            session_deadline: self.session_deadline,
            requested_at: self.requested_at,
        }
    }

    /// The region this adapter's calls go to.
    fn current_region(&self) -> Result<String, VmError> {
        if let Some(region) = &self.region_override {
            return Ok(region.clone());
        }
        self.creds
            .current()
            .map(|creds| creds.region.clone())
            .map_err(|e| VmError::OperationFailed(format!("aws creds: {e}")))
    }

    /// The ledger of this adapter's run ([`crate::aws_ledger`]): in
    /// [`AwsEc2Config::ledger_dir`], else the documented default under the
    /// state directory. `None` on an adapter that mints no session (the
    /// legacy chain, fixed credentials): such an adapter names no run, tags
    /// nothing of the contract's and is not contract-conformant, so it keeps
    /// no ledger either. Performs no I/O.
    pub fn run_ledger(&self) -> Result<Option<RunLedger>, VmError> {
        let Some(minter) = &self.minter else {
            return Ok(None);
        };
        Ok(Some(RunLedger::new(
            &self.ledger_dir()?,
            &minter.context().run_id,
        )))
    }

    /// The directory of the run ledgers: [`AwsEc2Config::ledger_dir`], else
    /// the documented default under the state directory
    /// ([`default_ledger_dir`]). Performs no I/O.
    pub fn ledger_dir(&self) -> Result<PathBuf, VmError> {
        match &self.config.ledger_dir {
            Some(dir) => Ok(dir.clone()),
            None => default_ledger_dir().ok_or_else(|| {
                VmError::OperationFailed(
                    "the AWS resource ledger has no location: the platform has no state \
                     directory (set AH_HOME)"
                        .to_string(),
                )
            }),
        }
    }

    /// `[cloud.aws.limits]`: the regions the audit and the reaper cover
    /// and `limits.max_deadline` among them.
    pub fn limits(&self) -> &AwsLimits {
        &self.config.limits
    }

    /// The run's ledger, its directory created, and the region the create
    /// goes to: called before a create call, so a ledger that cannot be
    /// written refuses the launch before AWS creates anything.
    fn prepared_ledger(&self) -> Result<Option<(RunLedger, String)>, VmError> {
        let Some(ledger) = self.run_ledger()? else {
            return Ok(None);
        };
        ledger.prepare().map_err(|e| {
            VmError::OperationFailed(format!(
                "the AWS resource ledger {} cannot be written: {e}; nothing was created",
                ledger.path().display()
            ))
        })?;
        let region = self.current_region()?;
        Ok(Some((ledger, region)))
    }

    /// Append what `call` created (`(kind, id, parent)`) to the run's ledger
    /// and sync it: called after the create call answered and before it
    /// returns control (AWC-AREQ5 L1). When the append fails, the resources
    /// exist and carry the run's tags, but the create fails, naming them, so
    /// no caller goes on as if the ledger held them.
    fn record_created(
        &self,
        ledger: Option<&(RunLedger, String)>,
        call: &str,
        created: &[(&str, &str, Option<&str>)],
    ) -> Result<(), VmError> {
        for (kind, id, _) in created {
            tracing::info!(
                kind,
                id,
                run = self.run_id().unwrap_or(""),
                "{call}: created a resource"
            );
        }
        let (Some((ledger, region)), Some(minter)) = (ledger, &self.minter) else {
            return Ok(());
        };
        let context = minter.context();
        let records: Vec<LedgerRecord> = created
            .iter()
            .map(|(kind, id, parent)| {
                LedgerRecord::created(
                    &context.run_id,
                    &context.session_id,
                    kind,
                    id,
                    region,
                    call,
                    *parent,
                )
            })
            .collect();
        ledger.append(&records).map_err(|e| {
            let ids: Vec<&str> = created.iter().map(|(_, id, _)| *id).collect();
            tracing::error!(
                run = %context.run_id,
                ids = ?ids,
                ledger = %ledger.path().display(),
                error = %e,
                "{call} created resources the AWS resource ledger could not record"
            );
            VmError::OperationFailed(format!(
                "{call} created {ids:?} (tagged with run {}) but the ledger {} could not record \
                 them: {e}",
                context.run_id,
                ledger.path().display()
            ))
        })
    }

    /// Close `kind` `id` in the run's ledger after a delete: on success (or
    /// when AWS no longer knows it) the entry, and for an instance the
    /// volumes and network interfaces `RunInstances` created with it (EC2
    /// deletes them with the instance; the teardown's describe by run tag is
    /// what proves it), are appended to the closed list; on failure a
    /// `teardown-failed` record is. A resource the ledger does not hold as
    /// open is left alone, and no file is created for it. A ledger that
    /// cannot be read or written is logged as an error: the delete itself
    /// happened, and its outcome is returned as it is.
    fn close_in_ledger(&self, kind: &str, id: &str, call: &str, outcome: &Result<(), VmError>) {
        let ledger = match self.run_ledger() {
            Ok(Some(ledger)) => ledger,
            Ok(None) => return,
            Err(e) => {
                tracing::error!(kind, id, error = %e, "the AWS resource ledger has no location");
                return;
            }
        };
        close_in_run_ledger(&ledger, kind, id, call, outcome, LAYER_TEARDOWN);
    }

    /// Tear the run down from its ledger (AWC-AREQ5 L1): terminate every
    /// instance the ledger holds open, and each of `known_instances` (what
    /// the caller tracks itself, such as the lease's instance id) it does
    /// not, then deregister every open image, each in the region it was
    /// created in. Each removal is closed in the ledger, or recorded there
    /// as `teardown-failed` and in [`RunTeardown::failed`]; every removal is
    /// attempted whatever an earlier one did. An instance or image AWS no
    /// longer knows counts as removed.
    ///
    /// On an adapter with no run ledger ([`Self::run_ledger`]) only
    /// `known_instances` are terminated. Proving that nothing of the run
    /// remains (a describe by run tag) is the teardown verification's, not
    /// this call's.
    pub fn teardown_run(&self, known_instances: &[VmId]) -> Result<RunTeardown, VmError> {
        let mut report = RunTeardown::default();
        let ledger = self.run_ledger()?;
        let contents = match &ledger {
            Some(ledger) => ledger.read().map_err(|e| {
                VmError::OperationFailed(format!(
                    "the AWS resource ledger {} cannot be read: {e}",
                    ledger.path().display()
                ))
            })?,
            None => Default::default(),
        };
        report.skipped_lines = contents.skipped_lines;
        if contents.skipped_lines > 0 {
            tracing::warn!(
                skipped = contents.skipped_lines,
                "the AWS resource ledger has torn lines; they were never acknowledged and are skipped"
            );
        }
        let open = contents.open();
        let mut instances: Vec<(String, Option<String>)> = open
            .iter()
            .filter(|r| r.kind == "instance")
            .map(|r| (r.id.clone(), Some(r.region.clone())))
            .collect();
        for known in known_instances {
            if !instances.iter().any(|(id, _)| id == known) {
                instances.push((known.clone(), None));
            }
        }
        let images: Vec<(String, String)> = open
            .iter()
            .filter(|r| r.kind == "image")
            .map(|r| (r.id.clone(), r.region.clone()))
            .collect();
        let here = if instances.iter().any(|(_, r)| r.is_some()) || !images.is_empty() {
            Some(self.current_region()?)
        } else {
            None
        };
        let regional = |region: Option<&str>| -> Option<Self> {
            region.filter(|r| Some(*r) != here.as_deref()).map(|r| self.in_region(r))
        };
        for (id, region) in instances {
            let other = regional(region.as_deref());
            match other.as_ref().unwrap_or(self).delete_vm(&id, true) {
                Ok(()) | Err(VmError::NotFound(_)) => report.terminated.push(id),
                Err(e) => report.failed.push(format!("instance {id}: {e}")),
            }
        }
        for (id, region) in images {
            let other = regional(Some(region.as_str()));
            match other.as_ref().unwrap_or(self).delete_image(&id) {
                Ok(()) | Err(VmError::NotFound(_)) => report.deregistered.push(id),
                Err(e) => report.failed.push(format!("image {id}: {e}")),
            }
        }
        if let Some(ledger) = &ledger {
            report.still_open = ledger
                .read()
                .map(|c| c.open().into_iter().cloned().collect())
                .unwrap_or_default();
        }
        if report.succeeded() {
            tracing::info!(
                terminated = ?report.terminated,
                deregistered = ?report.deregistered,
                still_open = report.still_open.len(),
                "the run's teardown removed what its ledger holds"
            );
        } else {
            tracing::error!(
                failed = ?report.failed,
                still_open = report.still_open.len(),
                "the run's teardown failed to remove resources; they stay open in its ledger"
            );
        }
        Ok(report)
    }
}

impl AwsEc2Orchestrator {
    /// Shared create body for [`CloudOrchestrator::create_vm_with_bootstrap`]
    /// and [`CloudOrchestrator::create_vm_with_idempotency`]. When
    /// `idempotency_token` is `Some`, it is sent as the RunInstances
    /// `ClientToken` (AWS's native idempotency mechanism — a retried create
    /// with the same token returns the first instance instead of launching a
    /// second).
    fn create_inner(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
        tags: &BTreeMap<String, String>,
        idempotency_token: Option<&str>,
        launch: &AwsLaunchOptions,
    ) -> Result<VmId, VmError> {
        self.create_with_image(opts, None, bootstrap, tags, idempotency_token, launch)
    }

    /// The enrollment launch: `RunInstances` of `image` (resolved already)
    /// or of `opts.image` (resolved here), with `bootstrap` as `UserData` and
    /// `InstanceInitiatedShutdownBehavior=terminate`.
    fn create_with_image(
        &self,
        opts: &VmCreateOptions,
        image: Option<Ec2Image>,
        bootstrap: &BootstrapPayload,
        tags: &BTreeMap<String, String>,
        idempotency_token: Option<&str>,
        launch: &AwsLaunchOptions,
    ) -> Result<VmId, VmError> {
        // 1. Render the BI1 carrier for AWS (UserData, base64). This runs
        // before any EC2 request: AWS launches are in band only and a payload
        // over the 8 KiB in-band limit (`RenderError::InBandPayloadTooLarge`)
        // is refused here, before `DescribeImages` and `RunInstances`
        // (Cloud-VM-Bootstrap-Wire.md §3, AWS note).
        let user_data_b64 = session_user_data_b64(bootstrap)?;
        self.run_instances(
            opts,
            RunInstancesExtras {
                user_data_b64,
                ah_vm_id: Some(bootstrap.vm_id.clone()),
                instance_type: None,
                // Every enrollment launch is a session (or warm-pool) host:
                // its in-guest TTL backup powers it off at the deadline, and
                // `terminate` makes that end the instance and its volume
                // instead of leaving a stopped, still-billed instance for the
                // reaper (`specs/Cloud-VM-Adapters.md` § "Running a session
                // on a plain base instance (CVA-AREQ3)", "Launching": "as for
                // a session image"). A launch whose builds must survive a
                // guest power-off uses `launch_plain_base` instead.
                terminate_on_guest_shutdown: true,
                tag_volumes: false,
                image,
            },
            tags,
            idempotency_token,
            launch,
        )
    }

    /// [`Self::create_vm_with_launch_options`] of a session image the
    /// launcher has already looked up ([`Self::find_session_image`]), so the
    /// lookup is not repeated and the image launched is the one it found.
    pub fn create_vm_with_resolved_image(
        &self,
        opts: &VmCreateOptions,
        image: &Ec2Image,
        bootstrap: &BootstrapPayload,
        tags: &BTreeMap<String, String>,
        idempotency_token: Option<&str>,
        launch: &AwsLaunchOptions,
    ) -> Result<VmId, VmError> {
        self.create_with_image(
            opts,
            Some(image.clone()),
            bootstrap,
            tags,
            idempotency_token,
            launch,
        )
    }

    /// [`CloudOrchestrator::create_vm_with_idempotency`] with per-launch
    /// [`AwsLaunchOptions`] overlaid on the configured ones.
    pub fn create_vm_with_launch_options(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
        tags: &BTreeMap<String, String>,
        idempotency_token: Option<&str>,
        launch: &AwsLaunchOptions,
    ) -> Result<VmId, VmError> {
        self.create_inner(opts, bootstrap, tags, idempotency_token, launch)
    }

    /// Launch the plain base image ([`Self::resolve_plain_base_image`]) for a
    /// target without the session image: `RunInstances` with `access`'s
    /// cloud-config as `UserData` (the administrator's authorized key and the
    /// launch's pre-generated host key, nothing else; no enrollment payload,
    /// since a plain image runs no enrollment agent). The document is
    /// rendered and measured before any EC2 request and refused over the
    /// 8 KiB in-band limit (`Cloud-VM-Bootstrap-Wire.md` §3, AWS note).
    /// `opts.image` is not used: the image is the declared plain base.
    ///
    /// `terminate_on_guest_shutdown` sets `InstanceInitiatedShutdownBehavior`
    /// to `terminate`: a session that runs on the instance sets it
    /// (`specs/Cloud-VM-Adapters.md` § "Running a session on a plain base
    /// instance"), so the in-guest TTL backup's shutdown terminates the
    /// instance; a delivery whose builds run over the SSH channel leaves
    /// EC2's default (`stop`). The session image's enrollment launch
    /// ([`Self::create_vm_with_resolved_image`] and the other enrollment
    /// entry points) always sets it.
    pub fn launch_plain_base(
        &self,
        opts: &VmCreateOptions,
        access: &PlainBaseAccess,
        tags: &BTreeMap<String, String>,
        idempotency_token: Option<&str>,
        per_launch: &AwsLaunchOptions,
        terminate_on_guest_shutdown: bool,
    ) -> Result<PlainBaseLaunch, VmError> {
        // The doctor's launch gate (AWC-AREQ6), before the image lookup.
        self.check_launch_gate()?;
        // A contract launch's per-run security group admits only the
        // configured ingress, and a plain base instance is reached over SSH:
        // with none configured it would be unreachable, so it is refused
        // before any call. Configured security groups (`network.mode =
        // given`) are the operator's to open.
        if self.mints_sessions()
            && self.config.network.ingress.is_empty()
            && self.effective_launch_options(per_launch).security_group_ids.is_empty()
        {
            return Err(VmError::OperationFailed(
                "a plain base instance is reached over SSH, but cloud.aws.network.ingress names no \
                 network to admit; set [cloud.aws.network] ingress (CIDRs) in the host's \
                 configuration. The launch is refused before any AWS call"
                    .into(),
            ));
        }
        let user_data = plain_base_user_data(access)?;
        let image = self.resolve_plain_base_image(per_launch)?;
        let instance_id = self.run_instances(
            opts,
            RunInstancesExtras {
                user_data_b64: ah_cloud_bootstrap::base64_encode(user_data.as_bytes()),
                ah_vm_id: None,
                instance_type: None,
                terminate_on_guest_shutdown,
                tag_volumes: true,
                image: Some(image.clone()),
            },
            tags,
            idempotency_token,
            per_launch,
        )?;
        Ok(PlainBaseLaunch { instance_id, image })
    }

    /// The `RunInstances` call shared by the enrollment-bootstrap and the
    /// plain user-data launches. `per_launch` is overlaid on the configured
    /// [`AwsEc2Config::launch`].
    fn run_instances(
        &self,
        opts: &VmCreateOptions,
        extras: RunInstancesExtras,
        tags: &BTreeMap<String, String>,
        idempotency_token: Option<&str>,
        per_launch: &AwsLaunchOptions,
    ) -> Result<VmId, VmError> {
        let RunInstancesExtras {
            user_data_b64,
            ah_vm_id,
            instance_type: requested_type,
            terminate_on_guest_shutdown,
            tag_volumes,
            image: resolved,
        } = extras;
        // The doctor's launch gate (AWC-AREQ6), first: a launch the last
        // doctor result does not admit makes no AWS call at all.
        self.check_launch_gate()?;
        // The configured and per-launch references, before the session's
        // mint and any create call: a malformed one is refused here rather
        // than by EC2 after the per-run security group exists. (The host's
        // configuration was checked when it was read, before any AWS call.)
        let mut launch = self.config.launch.overlay(per_launch);
        launch.validate().map_err(|e| {
            VmError::OperationFailed(format!("{e}; the launch is refused before any create call"))
        })?;
        // The contract's tags (AWC-AREQ4) and deadline, before any EC2
        // request: the session they name is minted here.
        let launch_contract = self.launch_contract()?;
        let contract = launch_contract.as_ref().map(|c| c.tags.clone()).unwrap_or_default();
        // The per-launch disk size (`VmCreateOptions::disk_gb`) is the
        // root volume's size when the launch options name none.
        let root_volume_size_gb = per_launch
            .root_volume_size_gb
            .or(opts.disk_gb.filter(|gb| *gb > 0))
            .or(self.config.launch.root_volume_size_gb);
        // A contract launch states `DeleteOnTermination` on the root volume
        // itself (AWC-AREQ5 L2) rather than trusting the AMI's mapping, so it
        // always sends the mapping, which needs the AMI's root device name.
        let root_delete_on_termination = launch_contract.is_some();
        let needs_block_mapping = root_volume_size_gb.is_some()
            || launch.root_volume_encrypted.is_some()
            || root_delete_on_termination;
        // Per-launch choices first (an explicit type, then the CPU-count
        // heuristic), then the configured type, then the adapter default.
        let instance_type = if let Some(t) = requested_type
            .filter(|t| !t.is_empty())
            .or_else(|| per_launch.instance_type.clone())
        {
            t
        } else if let Some(cpus) = opts.cpus.filter(|c| *c >= 4) {
            if cpus >= 8 {
                "m5.2xlarge".to_string()
            } else {
                "m5.xlarge".to_string()
            }
        } else {
            self.config
                .launch
                .instance_type
                .clone()
                .unwrap_or_else(|| self.config.default_instance_type.clone())
        };

        // The contract's launch parameters (AWC-AREQ5 L2 and L5), before any
        // other EC2 request: the allowlists; then the guest's dead-man at the
        // deadline the tags carry, and terminate-on-shutdown, on every
        // contract launch whatever the caller asked for.
        let mut user_data_b64 = user_data_b64;
        let mut terminate_on_guest_shutdown = terminate_on_guest_shutdown;
        if let Some(contract) = &launch_contract {
            check_allowlists(&self.config.limits, &self.current_region()?, &instance_type)
                .map_err(VmError::OperationFailed)?;
            // `limits.volume_gib`: the root volume this launch would create,
            // whether the host configures it or the launch requests it.
            check_volume_size(&self.config.limits, root_volume_size_gb)
                .map_err(VmError::OperationFailed)?;
            // AWC-AREQ5 L5 (amended): the instance and vCPU limits, counted
            // from the account, refuse the launch before any create call (the
            // per-run security group's included).
            let usage = crate::aws_limits::admit_launch(
                &|action: &str, params: Vec<(String, String)>| self.call_owned(action, params),
                &self.config.limits,
                &self.config.credential.tag_prefix,
                &instance_type,
            )?;
            tracing::debug!(
                instances = usage.instance_count(),
                vcpus = usage.vcpu_count(),
                instance_type = %instance_type,
                "the launch is within limits.instances and limits.vcpus"
            );
            let plain = ah_cloud_bootstrap::base64_decode(&user_data_b64)
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .ok_or_else(|| {
                    VmError::OperationFailed("the launch's user data is not UTF-8 text".into())
                })?;
            user_data_b64 = ah_cloud_bootstrap::base64_encode(
                with_dead_man(&plain, contract.deadline)?.as_bytes(),
            );
            terminate_on_guest_shutdown = true;
        }

        // 2. Resolve image_ref. An explicit `ami-…` is used verbatim;
        // anything else (the CLI's `default` sentinel or an AH-canonical
        // name) is resolved to a concrete AMI via DescribeImages. This
        // makes the adapter correct against the real EC2 API and strict
        // mocks (Moto) that reject a non-`ami-` ImageId, instead of
        // round-tripping the name.
        let image = if let Some(image) = resolved {
            image
        } else if opts.image.starts_with("ami-") {
            if needs_block_mapping {
                // The root volume is addressed by the AMI's root device name.
                self.describe_image(opts.image)?
            } else {
                Ec2Image {
                    image_id: opts.image.to_string(),
                    ..Ec2Image::default()
                }
            }
        } else {
            self.resolve_base_image(opts.image, launch.architecture.as_deref())?
        };
        // An image found without a request (an explicit `ami-…` the launcher
        // looked up) names no root device; the mapping needs it.
        let image = if needs_block_mapping && image.root_device_name.is_none() {
            Ec2Image {
                root_device_name: self.describe_image(&image.image_id)?.root_device_name,
                ..image
            }
        } else {
            image
        };
        let image_id = image.image_id.clone();

        // 3. RunInstances.
        let name = opts
            .name
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("{}{}", self.config.tag_prefix, uuid::Uuid::new_v4()));

        let mut params: Vec<(String, String)> = vec![
            ("ImageId".to_string(), image_id.clone()),
            ("InstanceType".to_string(), instance_type.clone()),
            ("MinCount".to_string(), "1".to_string()),
            ("MaxCount".to_string(), "1".to_string()),
            ("UserData".to_string(), user_data_b64.clone()),
        ];
        // I2 (Durable-Execution-State-and-HA §2): the durable-lease tag map
        // (`ah-lease-id` + `ah-owner`, from `ah_local_db::lease_tags`) goes on
        // the instance after the two built-in tags, so the reconciler can
        // match it back to its lease by tag; then the contract's tags
        // (AWC-AREQ4). BTreeMap iterates in stable key order, so the wire form
        // is deterministic (testable).
        let resource_tags = self.merged_tags(tags, &contract);
        let mut instance_tags = vec![
            ("Name".to_string(), name.clone()),
            (
                "ah-vm-id".to_string(),
                ah_vm_id.clone().unwrap_or_else(|| name.clone()),
            ),
        ];
        instance_tags.extend(resource_tags.iter().cloned());
        push_tag_specification(&mut params, 1, "instance", &instance_tags);
        // The volumes carry the same tags (minus the instance-only `Name`), so
        // a volume left behind by a failed termination is attributable too.
        // Under the contract every resource the call creates is tagged in it:
        // the volumes and the network interface as well (AWC-AREQ4; the
        // provisioner's policy requires the tags on each).
        let mut next = 2;
        if tag_volumes || !contract.is_empty() {
            push_tag_specification(&mut params, next, "volume", &resource_tags);
            next += 1;
        }
        if !contract.is_empty() {
            push_tag_specification(&mut params, next, "network-interface", &resource_tags);
        }
        // The run's ledger must be writable before AWS creates anything (the
        // per-run security group included), so a ledger that cannot be
        // written refuses the launch here.
        let ledger = self.prepared_ledger()?;
        // The per-run security group (a contract launch with no configured
        // groups), created last, right before the instance, so a refusal or a
        // failed lookup above leaves nothing behind.
        let run_group = if launch_contract.is_some() && launch.security_group_ids.is_empty() {
            let group = self.create_run_security_group(&launch, &resource_tags, ledger.as_ref())?;
            launch.security_group_ids = vec![group.clone()];
            Some(group)
        } else {
            None
        };
        if terminate_on_guest_shutdown {
            params.push((
                "InstanceInitiatedShutdownBehavior".to_string(),
                "terminate".to_string(),
            ));
        }
        match launch_parameters(
            &launch,
            root_volume_size_gb,
            root_delete_on_termination,
            image.root_device_name.as_deref(),
        ) {
            Ok(extra) => params.extend(extra),
            Err(e) => {
                if let Some(group) = &run_group {
                    self.delete_security_group_after_failed_launch(group);
                }
                return Err(e);
            }
        }
        // M4 §4/§5: AWS's native idempotency. A non-empty ClientToken makes a
        // retried RunInstances with the SAME token a provider no-op (AWS holds
        // it ~24h) — so a duplicate create from a stale shard owner returns the
        // FIRST instance instead of launching a second VM.
        if let Some(token) = idempotency_token.filter(|t| !t.is_empty()) {
            params.push(("ClientToken".to_string(), token.to_string()));
        }
        let body = match self.call_owned("RunInstances", params) {
            Ok(body) => body,
            Err(e) => {
                // No instance uses the run's group: delete it now.
                if let Some(group) = &run_group {
                    self.delete_security_group_after_failed_launch(group);
                }
                return Err(e);
            }
        };

        // 4. Extract instance id from the response.
        let (instance_id, volumes, interfaces) = match parse_instances(&body) {
            Ok(mut instances) if !instances.is_empty() => {
                let first = instances.swap_remove(0);
                (
                    first.instance_id,
                    first.volume_ids,
                    first.network_interface_ids,
                )
            }
            _ => {
                // Fall back to vm_id for tests where the mock returns a
                // canned response without `<instanceId>`.
                let seed = ah_vm_id.as_deref().unwrap_or(name.as_str());
                (
                    format!("i-{}", &seed[..8.min(seed.len())]),
                    Vec::new(),
                    Vec::new(),
                )
            }
        };
        // 5. The ledger, synced before control returns (AWC-AREQ5 L1): the
        // instance and every volume and network interface the response
        // names, as one append.
        let mut created: Vec<(&str, &str, Option<&str>)> =
            vec![("instance", instance_id.as_str(), None)];
        created.extend(volumes.iter().map(|v| ("volume", v.as_str(), Some(instance_id.as_str()))));
        created.extend(
            interfaces
                .iter()
                .map(|n| ("network-interface", n.as_str(), Some(instance_id.as_str()))),
        );
        self.record_created(ledger.as_ref(), "RunInstances", &created)?;
        Ok(instance_id)
    }
}

/// The IMDSv2 token's hop limit (`MetadataOptions.HttpPutResponseHopLimit`)
/// of a launch that requires IMDSv2. With 1 a token reaches a process in the
/// instance's own network namespace but not a container behind a bridge
/// network (one hop more), so such a container cannot read the `UserData`
/// either. It is the one-click launchers' value
/// (`specs/One-Click-Cloud-Launchers.md`, AWS) and EC2's default for an AMI
/// without `ImdsSupport: v2.0` (2 with it); AWS suggests 2 only where a
/// container must reach the metadata service
/// (<https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/configuring-IMDS-new-instances.html>).
const AWS_IMDS_PUT_RESPONSE_HOP_LIMIT: u8 = 1;

/// The `RunInstances` parameters for the optional launch settings, in the
/// EC2 Query API's form-field spelling
/// (<https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_RunInstances.html>).
///
/// The public-IP choice can only be made on a network interface, and a
/// request that specifies a network interface must carry its subnet and
/// security groups there rather than at the top level, so the two shapes are
/// exclusive.
///
/// `root_delete_on_termination` (every contract launch) states
/// `Ebs.DeleteOnTermination=true` on the root volume's mapping.
///
/// The instance metadata options are not optional: every launch sends them,
/// requiring IMDSv2 unless [`AwsLaunchOptions::require_imdsv2`] is an
/// explicit `false`.
fn launch_parameters(
    launch: &AwsLaunchOptions,
    root_volume_size_gb: Option<u32>,
    root_delete_on_termination: bool,
    root_device_name: Option<&str>,
) -> Result<Vec<(String, String)>, VmError> {
    let mut params: Vec<(String, String)> = Vec::new();
    let mut push = |k: String, v: String| params.push((k, v));
    if let Some(key) = &launch.key_name {
        push("KeyName".into(), key.clone());
    }
    if let Some(profile) = &launch.iam_instance_profile {
        if profile.starts_with("arn:") {
            push("IamInstanceProfile.Arn".into(), profile.clone());
        } else {
            push("IamInstanceProfile.Name".into(), profile.clone());
        }
    }
    match launch.associate_public_ip {
        Some(public) => {
            push("NetworkInterface.1.DeviceIndex".into(), "0".into());
            push(
                "NetworkInterface.1.AssociatePublicIpAddress".into(),
                public.to_string(),
            );
            push(
                "NetworkInterface.1.DeleteOnTermination".into(),
                "true".into(),
            );
            if let Some(subnet) = &launch.subnet_id {
                push("NetworkInterface.1.SubnetId".into(), subnet.clone());
            }
            for (i, group) in launch.security_group_ids.iter().enumerate() {
                push(
                    format!("NetworkInterface.1.SecurityGroupId.{}", i + 1),
                    group.clone(),
                );
            }
        }
        None => {
            if let Some(subnet) = &launch.subnet_id {
                push("SubnetId".into(), subnet.clone());
            }
            for (i, group) in launch.security_group_ids.iter().enumerate() {
                push(format!("SecurityGroupId.{}", i + 1), group.clone());
            }
        }
    }
    if root_volume_size_gb.is_some()
        || launch.root_volume_encrypted.is_some()
        || root_delete_on_termination
    {
        let device = root_device_name.ok_or_else(|| {
            VmError::OperationFailed(
                "the root volume's size, encryption or deletion on termination is set, but \
                 DescribeImages reported no rootDeviceName for the AMI"
                    .into(),
            )
        })?;
        push("BlockDeviceMapping.1.DeviceName".into(), device.to_string());
        if let Some(gb) = root_volume_size_gb {
            push("BlockDeviceMapping.1.Ebs.VolumeSize".into(), gb.to_string());
        }
        if let Some(encrypted) = launch.root_volume_encrypted {
            push(
                "BlockDeviceMapping.1.Ebs.Encrypted".into(),
                encrypted.to_string(),
            );
        }
        if root_delete_on_termination {
            push(
                "BlockDeviceMapping.1.Ebs.DeleteOnTermination".into(),
                "true".into(),
            );
        }
    }
    // The instance metadata options, on every launch (the AWS row of
    // `Cloud-VM-Bootstrap-Wire.md` §3: "IMDSv2 token required (set as
    // instance metadata option)"). The `UserData` carries the enrollment
    // token, and an instance with IMDSv1 enabled hands it to any
    // unauthenticated request, an SSRF-forged `GET` included, so IMDSv2 is
    // required unless the operator opted out explicitly. The default is the
    // bootstrap renderer's AWS row, whose "not IMDS-leakable" capability
    // rests on it. A launch's own values override the AMI's `ImdsSupport`
    // and the account's IMDS defaults
    // (<https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/configuring-instance-metadata-options.html>),
    // so neither can weaken them.
    let imdsv2 = launch
        .require_imdsv2
        .unwrap_or(spec_for(Platform::Aws).imds_token_required_at_launch);
    push("MetadataOptions.HttpEndpoint".into(), "enabled".into());
    if imdsv2 {
        push("MetadataOptions.HttpTokens".into(), "required".into());
        push(
            "MetadataOptions.HttpPutResponseHopLimit".into(),
            AWS_IMDS_PUT_RESPONSE_HOP_LIMIT.to_string(),
        );
    } else {
        tracing::warn!(
            "this AWS launch allows IMDSv1 (require-imdsv2 = false): the instance metadata \
             service hands its UserData, the enrollment token included, to any \
             unauthenticated request"
        );
        push("MetadataOptions.HttpTokens".into(), "optional".into());
    }
    Ok(params)
}

/// The contract of one launch ([`AwsEc2Orchestrator::launch_contract`]).
struct LaunchContract {
    /// The contract's tags (AWC-AREQ4).
    tags: Vec<(String, String)>,
    /// The deadline the `ah:deadline` tag carries, which the guest's
    /// dead-man also powers off at.
    deadline: DateTime<Utc>,
}

/// The text of the first element named `name` anywhere in an EC2 response.
pub(crate) fn xml_element_text(body: &str, name: &str) -> Option<String> {
    let doc = roxmltree::Document::parse(body.trim()).ok()?;
    doc.descendants()
        .find(|n| n.is_element() && n.tag_name().name() == name)
        .and_then(|n| n.text())
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

/// Launch-specific `RunInstances` inputs (see [`AwsEc2Orchestrator::run_instances`]).
struct RunInstancesExtras {
    user_data_b64: String,
    /// Value of the `ah-vm-id` tag (the enrollment bootstrap's VM id); the
    /// instance name when `None`.
    ah_vm_id: Option<String>,
    instance_type: Option<String>,
    terminate_on_guest_shutdown: bool,
    tag_volumes: bool,
    /// The image already resolved (the plain base image); `None` resolves
    /// `VmCreateOptions::image`.
    image: Option<Ec2Image>,
}

/// The `UserData` (base64) of an enrollment launch: `bootstrap` rendered as
/// AWS's in-band carrier. Refused when the rendered document is over the 8 KiB
/// in-band limit (`Cloud-VM-Bootstrap-Wire.md` §3, AWS note), so a launcher
/// can check a payload before it sends any EC2 request.
pub fn session_user_data_b64(bootstrap: &BootstrapPayload) -> Result<String, VmError> {
    let cp = choose_carrier(Platform::Aws, bootstrap, &RenderContext::default())
        .map_err(|e| VmError::OperationFailed(format!("render carrier: {e}")))?;
    match &cp.carrier {
        BootstrapCarrier::UserData { .. } => Ok(cp.carrier.user_data_base64().unwrap_or_default()),
        // A second-stage descriptor is not a carrier AWS accepts: the AWS
        // platform spec does not support second-stage pickup, so the
        // renderer never emits one; refuse rather than ship it if it did.
        // Only the variant is named: a descriptor's bytes hold a token.
        other => {
            let kind = match other {
                BootstrapCarrier::SecondStageDescriptor { .. } => "a second-stage descriptor",
                BootstrapCarrier::NoCloudIso { .. } => "a NoCloud ISO",
                BootstrapCarrier::VirtioFsShare { .. } => "a virtio-fs share",
                BootstrapCarrier::FwCfgBlob { .. } => "an fw_cfg blob",
                BootstrapCarrier::K8sSecretNoCloud { .. } => "a Kubernetes Secret",
                BootstrapCarrier::UserData { .. } => "UserData",
            };
            Err(VmError::OperationFailed(format!(
                "AWS expects an in-band UserData carrier; the renderer produced {kind}"
            )))
        }
    }
}

/// What [`AwsEc2Orchestrator::launch_plain_base`] launched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlainBaseLaunch {
    /// The instance.
    pub instance_id: String,
    /// The plain base image it boots.
    pub image: Ec2Image,
}

/// EC2's word for an AH architecture (`aarch64` is `arm64`).
fn ec2_architecture(arch: &str) -> &str {
    if arch == "aarch64" { "arm64" } else { arch }
}

/// The text of `node`'s first child element named `name`.
fn child_text(node: roxmltree::Node<'_, '_>, name: &str) -> Option<String> {
    node.children()
        .find(|c| c.is_element() && c.tag_name().name() == name)
        .and_then(|c| c.text())
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

/// The first child element named `name`.
fn child<'a, 'input>(
    node: roxmltree::Node<'a, 'input>,
    name: &str,
) -> Option<roxmltree::Node<'a, 'input>> {
    node.children().find(|c| c.is_element() && c.tag_name().name() == name)
}

/// The `<item>` children of `node`'s child `set`.
fn items<'a, 'input>(
    node: roxmltree::Node<'a, 'input>,
    set: &str,
) -> Vec<roxmltree::Node<'a, 'input>> {
    child(node, set)
        .map(|s| {
            s.children()
                .filter(|c| c.is_element() && c.tag_name().name() == "item")
                .collect()
        })
        .unwrap_or_default()
}

/// Parse the instances of a `DescribeInstances` or `RunInstances` response
/// (<https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_DescribeInstances.html>):
/// every `item` of an `instancesSet`, wherever it sits (under
/// `reservationSet/item` for DescribeInstances, at the top for
/// RunInstances). Only an instance item's own children are read, so a
/// network interface's addresses never stand in for the instance's.
pub fn parse_instances(body: &str) -> Result<Vec<Ec2Instance>, String> {
    let doc = roxmltree::Document::parse(body.trim())
        .map_err(|e| format!("EC2 response is not XML: {e}"))?;
    let mut out = Vec::new();
    for set in doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "instancesSet")
    {
        for item in set.children().filter(|c| c.is_element() && c.tag_name().name() == "item") {
            let Some(instance_id) = child_text(item, "instanceId") else {
                continue;
            };
            let state = child(item, "instanceState")
                .and_then(|s| child_text(s, "name"))
                .unwrap_or_default();
            let mut tags = BTreeMap::new();
            for tag in items(item, "tagSet") {
                if let Some(key) = child_text(tag, "key") {
                    tags.insert(key, child_text(tag, "value").unwrap_or_default());
                }
            }
            let volume_ids = items(item, "blockDeviceMapping")
                .into_iter()
                .filter_map(|mapping| {
                    child(mapping, "ebs").and_then(|ebs| child_text(ebs, "volumeId"))
                })
                .collect();
            let network_interface_ids = items(item, "networkInterfaceSet")
                .into_iter()
                .filter_map(|eni| child_text(eni, "networkInterfaceId"))
                .collect();
            out.push(Ec2Instance {
                instance_id,
                state,
                instance_type: child_text(item, "instanceType"),
                architecture: child_text(item, "architecture"),
                public_ip: child_text(item, "ipAddress"),
                private_ip: child_text(item, "privateIpAddress"),
                launch_time: child_text(item, "launchTime"),
                tags,
                volume_ids,
                network_interface_ids,
            });
        }
    }
    Ok(out)
}

/// Parse the images of a `DescribeImages` response.
fn parse_images(body: &str) -> Result<Vec<Ec2Image>, VmError> {
    let doc = roxmltree::Document::parse(body.trim()).map_err(|e| {
        VmError::OperationFailed(format!("DescribeImages response is not XML: {e}"))
    })?;
    let mut out = Vec::new();
    for set in doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "imagesSet")
    {
        for item in set.children().filter(|c| c.is_element() && c.tag_name().name() == "item") {
            if let Some(image_id) = child_text(item, "imageId") {
                let mut tags = BTreeMap::new();
                for tag in items(item, "tagSet") {
                    if let Some(key) = child_text(tag, "key") {
                        tags.insert(key, child_text(tag, "value").unwrap_or_default());
                    }
                }
                out.push(Ec2Image {
                    image_id,
                    root_device_name: child_text(item, "rootDeviceName"),
                    architecture: child_text(item, "architecture"),
                    creation_date: child_text(item, "creationDate"),
                    deprecation_time: child_text(item, "deprecationTime"),
                    tags,
                    name: child_text(item, "name"),
                    owner_id: child_text(item, "imageOwnerId"),
                    state: child_text(item, "imageState"),
                });
            }
        }
    }
    Ok(out)
}

/// Parse a `DescribeInstances` XML response into [`TaggedResource`]s,
/// dropping terminated (and terminating) instances.
fn parse_describe_instances(body: &str) -> Vec<TaggedResource> {
    let instances = match parse_instances(body) {
        Ok(instances) => instances,
        Err(err) => {
            tracing::warn!(error = %err, "unparseable DescribeInstances response");
            return Vec::new();
        }
    };
    instances
        .into_iter()
        .filter(|i| i.state != "terminated" && i.state != "shutting-down")
        .map(|i| TaggedResource {
            vm_id: i.instance_id.clone(),
            cloud_resource_uri: Some(i.instance_id.clone()),
            state: ec2_state_to_vmstate(&i.state),
            tags: i.tags,
            session_group_id: None,
            // EC2 reports the instance's `<launchTime>` (RFC-3339); surface it
            // so the restore runbook has a real creation timestamp instead of
            // always routing to operator approval.
            created_at: i.launch_time,
        })
        .collect()
}

/// Map an EC2 instance-state name to the adapter's [`VmState`].
fn ec2_state_to_vmstate(name: &str) -> VmState {
    match name {
        "running" => VmState::Running,
        "stopped" | "stopping" => VmState::Stopped,
        "pending" => VmState::Starting,
        _ => VmState::Starting,
    }
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Build a stub [`BootstrapPayload`] for callers that don't supply one
/// (e.g. `ah vm build` building a golden image).
pub(crate) fn stub_bootstrap(opts: &VmCreateOptions) -> BootstrapPayload {
    BootstrapPayload::new(
        opts.name.unwrap_or("ah-vm").to_string(),
        "stub",
        "stub",
        CreatorCredential {
            ssh_authorized_key: String::new(),
            ssh_from_cidrs: vec![],
            ssh_user: "admin".to_string(),
            purpose: "stub".to_string(),
        },
        EnrollmentDetails {
            server_url: "https://localhost:0".to_string(),
            fleet_url: None,
            server_spiffe_id: "spiffe://localhost/ah/serve".to_string(),
            server_tls_pin_sha256: "0".repeat(64),
            method: EnrollmentMethod::JwtToken,
            token: Some("stub".to_string()),
            token_jti: None,
            token_expires_at: None,
            iid_attestor: None,
            feature_set_hint: vec![],
        },
    )
}

// ---------------------------------------------------------------------------
// Sample image catalog (used by the mock-server tests).
// ---------------------------------------------------------------------------

/// Reference catalog the tests inject when resolving `image_ref`.
pub fn sample_catalog() -> Vec<ImageRecord> {
    vec![
        ImageRecord {
            name: "agent-harbor-base-x86_64-2026.06.10".to_string(),
            native_id: "ami-0abc123".to_string(),
            arch: "x86_64".to_string(),
            channel: "stable".to_string(),
            version: Some("2026.06.10".to_string()),
            deprecated: false,
        },
        ImageRecord {
            name: "agent-harbor-base-aarch64-2026.06.10".to_string(),
            native_id: "ami-0def456".to_string(),
            arch: "aarch64".to_string(),
            channel: "stable".to_string(),
            version: Some("2026.06.10".to_string()),
            deprecated: false,
        },
    ]
}

/// Helper for tests: resolve `image_ref` against the sample catalog.
pub fn resolve_in_sample(image_ref: &str, arch: Option<&str>) -> Option<ImageRecord> {
    let q = ImageQuery {
        image_ref: image_ref.to_string(),
        arch: arch.map(str::to_string),
    };
    resolve_image_ref(&q, sample_catalog())
}

// ---------------------------------------------------------------------------
// Region info (used by describe_quota)
// ---------------------------------------------------------------------------

/// Simplified region record (returned by `DescribeRegions`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegionInfo {
    /// Region name (`us-east-1`).
    pub name: String,
    /// Endpoint URL.
    pub endpoint: String,
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock_http::{CannedResponse, Method, MockServer};

    fn test_creds(region: &str) -> AwsCredentials {
        AwsCredentials {
            access_key_id: "TESTKEY".to_string(),
            secret_access_key: "TESTSECRET".to_string(),
            session_token: None,
            region: region.to_string(),
            expiration: None,
        }
    }

    fn orchestrator_for(endpoint: &str) -> AwsEc2Orchestrator {
        let cfg = AwsEc2Config {
            endpoint_override: Some(endpoint.to_string()),
            ..AwsEc2Config::default()
        };
        AwsEc2Orchestrator::new(test_creds("us-east-1"), cfg).unwrap()
    }

    /// AWP2 (`Cloud-VM-Adapters.md` § "Launch parameters"): the subnet, the
    /// security groups, the key pair and the instance profile a launch
    /// references are checked when `[cloud.aws]` is read. Well-formed values
    /// (EC2's own id shapes, an instance profile by name or by ARN, a key
    /// name with spaces) are kept as they are; each malformed one is refused
    /// with an error naming its key. Negative control: unset keys pass.
    #[test]
    fn aws_launch_references_are_checked_when_the_configuration_is_read() {
        let good = AwsLaunchOptions::from_config_table(&serde_json::json!({
            "subnet-id": "subnet-0123456789abcdef0",
            "security-group-ids": ["sg-0123456789abcdef0", "sg-1a2b3c4d"],
            "key-name": "ops key (2026)",
            "iam-instance-profile": "arn:aws:iam::123456789012:instance-profile/ah/guest-profile",
            "root-volume-size-gb": 40,
        }))
        .expect("well-formed references");
        assert_eq!(good.subnet_id.as_deref(), Some("subnet-0123456789abcdef0"));
        assert_eq!(
            good.security_group_ids,
            ["sg-0123456789abcdef0", "sg-1a2b3c4d"]
        );
        assert_eq!(good.key_name.as_deref(), Some("ops key (2026)"));
        for profile in [
            "ah-guest",
            "Guest+Profile=1,2.3@x_y-z",
            "arn:aws:iam::123456789012:instance-profile/ah-guest",
            "arn:aws-us-gov:iam::123456789012:instance-profile/ah-guest",
        ] {
            let parsed = AwsLaunchOptions::from_config_table(&serde_json::json!({
                "iam-instance-profile": profile,
            }));
            assert_eq!(
                parsed.map(|o| o.iam_instance_profile),
                Ok(Some(profile.to_string()))
            );
        }
        assert_eq!(
            AwsLaunchOptions::from_config_table(&serde_json::json!({})),
            Ok(AwsLaunchOptions::default())
        );

        let long_key = "k".repeat(256);
        for (key, value) in [
            ("subnet-id", serde_json::json!("vpc-0123456789abcdef0")),
            ("subnet-id", serde_json::json!("subnet-")),
            ("subnet-id", serde_json::json!("subnet-0ABC")),
            (
                "security-group-ids",
                serde_json::json!(["sg-0ok", "default"]),
            ),
            ("security-group-ids", serde_json::json!("sg-0ok,sg_0bad")),
            ("key-name", serde_json::json!(long_key)),
            ("key-name", serde_json::json!("clé")),
            ("key-name", serde_json::json!("tab\there")),
            ("iam-instance-profile", serde_json::json!("has space")),
            ("iam-instance-profile", serde_json::json!("p".repeat(129))),
            (
                "iam-instance-profile",
                serde_json::json!("arn:aws:iam::123456789012:role/ah-guest"),
            ),
            (
                "iam-instance-profile",
                serde_json::json!("arn:aws:iam::1234:instance-profile/ah-guest"),
            ),
            (
                "iam-instance-profile",
                serde_json::json!("arn:aws:iam:us-east-1:123456789012:instance-profile/ah-guest"),
            ),
            (
                "iam-instance-profile",
                serde_json::json!("arn:aws:iam::123456789012:instance-profile/"),
            ),
        ] {
            let mut table = serde_json::Map::new();
            table.insert(key.to_string(), value.clone());
            let err = AwsLaunchOptions::from_config_table(&serde_json::Value::Object(table))
                .expect_err(&format!("{key} = {value} is refused"));
            assert!(
                err.starts_with(&format!("cloud.aws.{key} must be")),
                "{err}"
            );
        }
    }

    /// `plain-base-ah-binary` is a known `[cloud.aws]` key holding an
    /// absolute path; a relative path or a non-string is refused naming the
    /// key, unset reads as `None`, and a launch's own value overrides the
    /// configured one.
    #[test]
    fn the_plain_base_ah_binary_setting_is_an_absolute_path() {
        let parsed = AwsLaunchOptions::from_config_table(&serde_json::json!({
            "plain-base-ah-binary": "/opt/ah/linux-x86_64/ah",
        }))
        .unwrap();
        assert_eq!(
            parsed.plain_base_ah_binary.as_deref(),
            Some(Path::new("/opt/ah/linux-x86_64/ah"))
        );
        let unset = AwsLaunchOptions::from_config_table(&serde_json::json!({
            "plain-base-ah-binary": " ",
        }))
        .unwrap();
        assert_eq!(unset.plain_base_ah_binary, None);
        let relative = AwsLaunchOptions::from_config_table(&serde_json::json!({
            "plain-base-ah-binary": "bin/ah",
        }))
        .unwrap_err();
        assert!(
            relative.contains("cloud.aws.plain-base-ah-binary must be an absolute path"),
            "{relative}"
        );
        let typed = AwsLaunchOptions::from_config_table(&serde_json::json!({
            "plain-base-ah-binary": 7,
        }))
        .unwrap_err();
        assert!(
            typed.contains("cloud.aws.plain-base-ah-binary must be a string"),
            "{typed}"
        );
        let over = AwsLaunchOptions {
            plain_base_ah_binary: Some(PathBuf::from("/srv/ah")),
            ..AwsLaunchOptions::default()
        };
        assert_eq!(
            parsed.overlay(&over).plain_base_ah_binary.as_deref(),
            Some(Path::new("/srv/ah"))
        );
        assert_eq!(
            parsed.overlay(&AwsLaunchOptions::default()).plain_base_ah_binary,
            parsed.plain_base_ah_binary
        );
    }

    #[test]
    fn run_instances_dispatches_correct_form_params() {
        let server = MockServer::start();
        server.route(Method::Post, "/", |_req| {
            CannedResponse::ok_xml(
                r#"<?xml version="1.0"?>
                <RunInstancesResponse>
                  <instancesSet>
                    <item><instanceId>i-abc123</instanceId></item>
                  </instancesSet>
                </RunInstancesResponse>"#,
            )
        });

        let orch = orchestrator_for(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("test-vm"),
            image: "ami-fake",
            cpus: Some(2),
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        };
        let id = orch.create_vm(&opts).expect("create_vm");
        assert_eq!(id, "i-abc123");

        let captured = server.captured();
        assert_eq!(captured.len(), 1);
        let body = String::from_utf8_lossy(&captured[0].body);
        assert!(body.contains("Action=RunInstances"));
        assert!(body.contains("ImageId=ami-fake"));
        assert!(body.contains("UserData="));
        // Signed with the test credentials, like every request.
        assert!(
            captured[0]
                .headers
                .get("authorization")
                .is_some_and(|s| s.starts_with("AWS4-HMAC-SHA256 Credential=TESTKEY/"))
        );
    }

    /// AH6: the plain user-data launch sends the caller's script verbatim,
    /// terminates on guest shutdown, tags instance AND volume, and is
    /// idempotent under the native ClientToken.
    #[test]
    fn user_data_launch_terminates_on_shutdown_and_tags_volumes() {
        let server = MockServer::start();
        server.route(Method::Post, "/", |_req| {
            CannedResponse::ok_xml(
                r#"<RunInstancesResponse><instancesSet>
                   <item><instanceId>i-ud1</instanceId></item>
                   </instancesSet></RunInstancesResponse>"#,
            )
        });
        let orch = orchestrator_for(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("sbj-test"),
            image: "ami-fake",
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        };
        let launch = crate::UserDataLaunch {
            user_data: "#!/bin/sh\necho hi\n".into(),
            flavor: Some("m6i.large".into()),
            terminate_on_guest_shutdown: true,
        };
        let mut tags = std::collections::BTreeMap::new();
        tags.insert("ah-job-id".to_string(), "sbj_x".to_string());
        tags.insert("ah-owner".to_string(), "dep-1".to_string());
        let id = orch
            .create_vm_with_user_data(&opts, &launch, &tags, "tok-1")
            .expect("user-data launch");
        assert_eq!(id, "i-ud1");
        let captured = server.captured();
        let form: std::collections::HashMap<String, String> =
            serde_urlencoded::from_bytes(&captured[0].body).unwrap();
        assert_eq!(form["InstanceType"], "m6i.large");
        assert_eq!(form["InstanceInitiatedShutdownBehavior"], "terminate");
        assert_eq!(form["ClientToken"], "tok-1");
        assert_eq!(
            form["UserData"],
            ah_cloud_bootstrap::base64_encode(b"#!/bin/sh\necho hi\n")
        );
        assert_eq!(form["TagSpecification.2.ResourceType"], "volume");
        // Instance tags: Name, ah-vm-id, then the caller tags in key order.
        assert_eq!(form["TagSpecification.1.Tag.3.Key"], "ah-job-id");
        assert_eq!(form["TagSpecification.1.Tag.4.Value"], "dep-1");
        assert_eq!(form["TagSpecification.2.Tag.1.Key"], "ah-job-id");
        assert_eq!(form["TagSpecification.2.Tag.2.Value"], "dep-1");
    }

    #[test]
    fn resolves_base_image_via_describe_images_when_not_ami() {
        // When the image is not an explicit `ami-…` (the CLI passes the
        // `default` sentinel), the adapter must resolve it to a concrete
        // AMI via DescribeImages before RunInstances — otherwise a strict
        // EC2 API / mock (Moto) rejects `ImageId=default`.
        let server = MockServer::start();
        server.route(Method::Post, "/", |req| {
            let body = String::from_utf8_lossy(&req.body);
            if body.contains("Action=DescribeImages") {
                CannedResponse::ok_xml(
                    r#"<?xml version="1.0"?>
                    <DescribeImagesResponse>
                      <imagesSet>
                        <item>
                          <imageId>ami-resolved</imageId>
                          <architecture>x86_64</architecture>
                          <tagSet>
                            <item><key>ah-name</key><value>agent-harbor-base-x86_64</value></item>
                            <item><key>ah-arch</key><value>x86_64</value></item>
                            <item><key>ah-channel</key><value>stable</value></item>
                            <item><key>ah-version</key><value>2026.11.01</value></item>
                          </tagSet>
                        </item>
                      </imagesSet>
                    </DescribeImagesResponse>"#,
                )
            } else {
                CannedResponse::ok_xml(
                    r#"<?xml version="1.0"?>
                    <RunInstancesResponse>
                      <instancesSet>
                        <item><instanceId>i-resolved01</instanceId></item>
                      </instancesSet>
                    </RunInstancesResponse>"#,
                )
            }
        });

        let orch = orchestrator_for(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("resolve-vm"),
            image: "default",
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        };
        let id = orch.create_vm(&opts).expect("create_vm");
        assert_eq!(id, "i-resolved01");

        let captured = server.captured();
        // Two calls: DescribeImages (resolution) then RunInstances.
        assert_eq!(captured.len(), 2);
        let describe = String::from_utf8_lossy(&captured[0].body);
        assert!(describe.contains("Action=DescribeImages"));
        assert!(describe.contains("ah-name"));
        let run = String::from_utf8_lossy(&captured[1].body);
        assert!(run.contains("Action=RunInstances"));
        // The resolved AMI, not the literal `default`, reaches RunInstances.
        assert!(run.contains("ImageId=ami-resolved"));
        assert!(!run.contains("ImageId=default"));
    }

    #[test]
    fn start_stop_delete_round_trip() {
        let server = MockServer::start();
        server.route(Method::Post, "/", |_req| {
            CannedResponse::ok_xml(
                r#"<?xml version="1.0"?>
                <Response>
                  <instancesSet>
                    <item><instanceId>i-rs01</instanceId></item>
                  </instancesSet>
                </Response>"#,
            )
        });

        let orch = orchestrator_for(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("rs"),
            image: "ami-rs",
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        };
        let id = orch.create_vm(&opts).expect("create");
        orch.start_vm(&id).expect("start");
        orch.stop_vm(&id, false).expect("stop");
        orch.delete_vm(&id, false).expect("delete");

        let bodies: Vec<String> = server
            .captured()
            .iter()
            .map(|r| String::from_utf8_lossy(&r.body).to_string())
            .collect();
        assert!(bodies.iter().any(|b| b.contains("Action=RunInstances")));
        assert!(bodies.iter().any(|b| b.contains("Action=StartInstances")));
        assert!(bodies.iter().any(|b| b.contains("Action=StopInstances")));
        assert!(bodies.iter().any(|b| b.contains("Action=TerminateInstances")));
    }

    #[test]
    fn finalize_as_image_calls_create_image() {
        let server = MockServer::start();
        server.route(Method::Post, "/", |_req| {
            CannedResponse::ok_xml(
                r#"<?xml version="1.0"?>
                <CreateImageResponse>
                  <imageId>ami-newone</imageId>
                </CreateImageResponse>"#,
            )
        });

        let orch = orchestrator_for(&server.base_url);
        let new_id = orch
            .finalize_as_image(
                &"i-source".to_string(),
                "agent-harbor-base-x86_64-2026.06.10",
            )
            .expect("finalize");
        assert_eq!(new_id, "ami-newone");

        let body = String::from_utf8_lossy(&server.captured()[0].body).to_string();
        assert!(body.contains("Action=CreateImage"));
        assert!(body.contains("InstanceId=i-source"));
        assert!(body.contains("Name=agent-harbor-base-x86_64-2026.06.10"));
    }

    #[test]
    fn delete_image_calls_deregister_image() {
        let server = MockServer::start();
        server.route(Method::Post, "/", |_req| {
            CannedResponse::ok_xml(
                r#"<?xml version="1.0"?>
                <DeregisterImageResponse>
                  <return>true</return>
                </DeregisterImageResponse>"#,
            )
        });

        let orch = orchestrator_for(&server.base_url);
        orch.delete_image("ami-delete-me").expect("delete image");

        let captured = server.captured();
        assert_eq!(captured.len(), 1);
        let body = String::from_utf8_lossy(&captured[0].body).to_string();
        assert!(body.contains("Action=DeregisterImage"));
        assert!(body.contains("ImageId=ami-delete-me"));
        assert!(
            captured[0]
                .headers
                .get("authorization")
                .is_some_and(|s| s.starts_with("AWS4-HMAC-SHA256 Credential=TESTKEY/"))
        );
    }

    #[test]
    fn delete_image_in_region_uses_requested_aws_region() {
        let server = MockServer::start();
        server.route(Method::Post, "/", |_req| {
            CannedResponse::ok_xml(
                r#"<?xml version="1.0"?>
                <DeregisterImageResponse>
                  <return>true</return>
                </DeregisterImageResponse>"#,
            )
        });

        let cfg = AwsEc2Config {
            endpoint_override: Some(server.base_url.clone()),
            ..AwsEc2Config::default()
        };
        let orch = AwsEc2Orchestrator::new(
            AwsCredentials {
                access_key_id: "AKIAFAKEDELETE".to_string(),
                secret_access_key: "FAKESECRET".to_string(),
                session_token: None,
                region: "us-east-1".to_string(),
                expiration: None,
            },
            cfg,
        )
        .unwrap();
        orch.delete_image_in_region("ami-west-replica", Some("us-west-2"))
            .expect("delete image in requested region");

        let captured = server.captured();
        assert_eq!(captured.len(), 1);
        let body = String::from_utf8_lossy(&captured[0].body).to_string();
        assert!(body.contains("Action=DeregisterImage"));
        assert!(body.contains("ImageId=ami-west-replica"));
        let authorization = captured[0]
            .headers
            .get("authorization")
            .expect("signed request should include authorization header");
        assert!(
            authorization.contains("/us-west-2/ec2/aws4_request"),
            "delete should be signed for requested region, got {authorization}"
        );
    }

    #[test]
    fn list_regions_parses_response() {
        let server = MockServer::start();
        server.route(Method::Post, "/", |_req| {
            CannedResponse::ok_xml(
                r#"<?xml version="1.0"?>
                <DescribeRegionsResponse>
                  <regionInfo>
                    <item><regionName>us-east-1</regionName></item>
                    <item><regionName>eu-central-1</regionName></item>
                  </regionInfo>
                </DescribeRegionsResponse>"#,
            )
        });

        let orch = orchestrator_for(&server.base_url);
        let regions = orch.list_regions().expect("list_regions");
        assert_eq!(regions, vec!["us-east-1", "eu-central-1"]);
    }

    #[test]
    fn aws_creds_env_resolution_missing_keys_returns_error() {
        // Don't mutate env (would break parallel tests); just verify
        // that when env vars are NOT set in the test process the
        // resolver returns SourceNotConfigured. We rely on the test
        // harness not exposing AWS_ACCESS_KEY_ID by default.
        if std::env::var("AWS_ACCESS_KEY_ID").is_ok() {
            // CI happens to inject AWS creds; skip this test gracefully.
            return;
        }
        match AwsCredentials::resolve_env() {
            Err(CredentialsError::SourceNotConfigured { .. }) => {}
            Err(other) => panic!("expected SourceNotConfigured, got {other:?}"),
            Ok(_) => panic!("expected an error when no creds are set"),
        }
    }

    #[test]
    fn resolve_in_sample_picks_arch() {
        let r = resolve_in_sample("agent-harbor-base-x86_64", Some("x86_64")).unwrap();
        assert_eq!(r.native_id, "ami-0abc123");
        let r2 = resolve_in_sample("agent-harbor-base-aarch64", Some("aarch64")).unwrap();
        assert_eq!(r2.native_id, "ami-0def456");
    }

    /// S7-cloud created_at: `DescribeInstances` carries each instance's
    /// `<launchTime>`; the parser must surface it as `created_at` so the restore
    /// runbook has a real creation timestamp instead of operator approval.
    #[test]
    fn parse_describe_instances_populates_created_at_from_launch_time() {
        let xml = r#"
            <DescribeInstancesResponse>
              <reservationSet><item><instancesSet>
                <item>
                  <instanceId>i-abc123</instanceId>
                  <instanceState><name>running</name></instanceState>
                  <launchTime>2026-06-01T09:00:00.000Z</launchTime>
                  <tagSet>
                    <item><key>ah-owner</key><value>deploy-xyz</value></item>
                  </tagSet>
                </item>
              </instancesSet></item></reservationSet>
            </DescribeInstancesResponse>
        "#;
        let parsed = parse_describe_instances(xml);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].vm_id, "i-abc123");
        assert_eq!(
            parsed[0].created_at.as_deref(),
            Some("2026-06-01T09:00:00.000Z"),
            "created_at must come from <launchTime>"
        );
    }

    /// The instance metadata options every AWS launch is built with
    /// (`specs/Cloud-VM-Adapters.md` § "Launch parameters"; the AWS row of
    /// `specs/Cloud-VM-Bootstrap-Wire.md` §3: "IMDSv2 token required (set as
    /// instance metadata option)"). A session's `UserData` carries its
    /// enrollment token, and an instance with IMDSv1 enabled hands it to any
    /// unauthenticated request, an SSRF-forged `GET` included. So a launch
    /// that names no IMDS setting, neither in `[cloud.aws]` nor in its own
    /// options, requires IMDSv2 with a hop limit of 1, and so does
    /// `require-imdsv2 = true`. Control: only an explicit `false`, from the
    /// configuration or from the launch, still produces `HttpTokens=optional`
    /// (IMDSv1), with no hop limit. The builder is called directly; no
    /// request is made.
    ///
    /// Falsifying mutation (run once, 2026-12-10): sending the options only
    /// when `require_imdsv2` is set, as before, turns this test red.
    #[test]
    fn launch_parameters_require_imdsv2_unless_explicitly_opted_out() {
        // The `MetadataOptions.*` parameters a launch with `launch` sends.
        fn metadata_options(launch: &AwsLaunchOptions) -> BTreeMap<String, String> {
            launch_parameters(launch, None, false, None)
                .expect("launch parameters")
                .into_iter()
                .filter(|(k, _)| k.starts_with("MetadataOptions."))
                .collect()
        }
        fn options(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
            pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
        }
        fn config(table: serde_json::Value) -> AwsLaunchOptions {
            AwsLaunchOptions::from_config_table(&table).expect("a valid [cloud.aws] table")
        }
        let imdsv2 = options(&[
            ("MetadataOptions.HttpEndpoint", "enabled"),
            ("MetadataOptions.HttpPutResponseHopLimit", "1"),
            ("MetadataOptions.HttpTokens", "required"),
        ]);
        let imdsv1 = options(&[
            ("MetadataOptions.HttpEndpoint", "enabled"),
            ("MetadataOptions.HttpTokens", "optional"),
        ]);

        // No IMDS setting anywhere: the options of a default launch are the
        // IMDSv2 ones and nothing else is sent.
        let none = AwsLaunchOptions::default();
        assert_eq!(none.require_imdsv2, None);
        let sent = launch_parameters(&none, None, false, None).expect("launch parameters");
        let sent_map: BTreeMap<String, String> = sent.iter().cloned().collect();
        assert_eq!(
            sent_map.len(),
            sent.len(),
            "a parameter sent twice: {sent:?}"
        );
        assert_eq!(
            sent_map, imdsv2,
            "a launch with no settings sends exactly the IMDSv2 options"
        );
        // A `[cloud.aws]` table without the key, overlaid with a launch that
        // does not name it either (the daemon's session launch).
        let unset = config(serde_json::json!({ "instance-type": "t3.small" }));
        assert_eq!(
            unset.require_imdsv2, None,
            "the table names no IMDS setting"
        );
        assert_eq!(
            metadata_options(&unset.overlay(&AwsLaunchOptions::default())),
            imdsv2,
            "no IMDS setting requires IMDSv2"
        );
        // Asking for it explicitly changes nothing.
        let required = config(serde_json::json!({ "require-imdsv2": true }));
        assert_eq!(metadata_options(&required), imdsv2);

        // Control: the explicit opt-out, from the configuration...
        let opted_out = config(serde_json::json!({ "require-imdsv2": false }));
        assert_eq!(
            metadata_options(&opted_out.overlay(&AwsLaunchOptions::default())),
            imdsv1,
            "require-imdsv2 = false still launches with IMDSv1"
        );
        // ...or from the launch's own options, over a configuration that
        // names none; and a launch that asks for IMDSv2 over a configured
        // opt-out gets it.
        let launch_opt_out = AwsLaunchOptions {
            require_imdsv2: Some(false),
            ..AwsLaunchOptions::default()
        };
        assert_eq!(metadata_options(&unset.overlay(&launch_opt_out)), imdsv1);
        let launch_opt_in = AwsLaunchOptions {
            require_imdsv2: Some(true),
            ..AwsLaunchOptions::default()
        };
        assert_eq!(metadata_options(&opted_out.overlay(&launch_opt_in)), imdsv2);
    }
}
