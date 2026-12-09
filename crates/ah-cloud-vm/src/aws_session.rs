// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The AWS credential resolver of `specs/Cloud-VM-AWS-Account-Contract.md`
//! AWC-AREQ2: every launch acts through a **short-lived STS session** (at
//! most one hour, named after the session) minted from the configured
//! **credential source**, and the session carries a **session policy** that
//! narrows the provisioner role to the launch's own run tag.
//!
//! # The five sources (`credential.source`)
//!
//! | `credential.source` | Mints the session by |
//! |---|---|
//! | `vault-static-key` (default) | `AssumeRole`, signed with the vault's `aws-provisioner` access key ([`crate::aws_provisioner`]) |
//! | `roles-anywhere` | `CreateSession` signed with the vault's certificate key ([`crate::aws_roles_anywhere`]), then a role-chained `AssumeRole` into the provisioner role |
//! | `profile` | the shared-profile chain (static keys, `credential_process`, SSO or `aws login` through the AWS CLI), then `AssumeRole` when `credential.role-arn` is set |
//! | `web-identity` | `AssumeRoleWithWebIdentity` with the OIDC token file, unsigned |
//! | `ambient` | the container (ECS task) or EC2 instance role, then `AssumeRole` when `credential.role-arn` is set |
//!
//! The previous values (`env`, `file`, `imds`, `auto`) still select the
//! legacy chain of [`crate::aws_credentials`] unchanged: no session is
//! minted and no policy is attached.
//!
//! # With no `[cloud.aws.credential]` table
//!
//! The compatibility rule of `credential.source` (decided by the manager on
//! 2026-11-27; `specs/Cloud-VM-AWS-Account-Contract.md`, the parameter table
//! and "Credential details" → "Configuration"): a host with no table gets
//! [`CredentialSelection::ContractDefault`], which
//! [`AwsCredentialConfig::resolve_source`] turns into the contract's default,
//! `vault-static-key`, whenever the vault holds a credential of kind
//! `aws-provisioner`, and only otherwise into the legacy chain, labelled
//! [`LEGACY_AMBIENT_LABEL`] so the launch log and `ah cloud aws doctor` can
//! say that it is not contract-conformant. The vault is checked first, so
//! ambient environment credentials never shadow the vault credential.
//!
//! # Which vault credential
//!
//! The vault credential is found by its **kind**, whatever it is called
//! (the manager's decision of 2026-11-27): the contract's recipe seals it
//! under the operator's label (`ah credentials push --kind aws-provisioner
//! --account <label>`). Exactly one such credential is used; with several,
//! `credential.vault-name` must name one, and otherwise the adapter is not
//! built and the error lists them; a `credential.vault-name` the vault does
//! not hold is an error naming it
//! ([`crate::aws_provisioner::find_provisioner_credential`]). The choice is
//! made when the adapter is built, before any STS or EC2 call.
//!
//! # Why `roles-anywhere` chains
//!
//! `CreateSession` accepts neither a session policy nor a session name
//! (<https://docs.aws.amazon.com/rolesanywhere/latest/userguide/authentication-create-session.html>),
//! so a Roles Anywhere session alone could not carry the run-tag narrowing
//! AWC-AREQ2 requires. The certificate therefore maps to an **entry role**
//! whose only permission is `sts:AssumeRole` into the provisioner role, the
//! exact counterpart of the static key's IAM user.
//!
//! # Profile and ambient without a role
//!
//! `profile` and `ambient` are for a person at a terminal and for a host that
//! already has a role. With no `credential.role-arn` the identity's own
//! credentials are used as they are: still temporary, but neither narrowed
//! nor renamed, and a warning says so. Set `credential.role-arn` to get the
//! narrowed, named session of the other sources.
//!
//! # Where the long-lived material lives
//!
//! Only in the vault and, for the duration of one [`SessionMinter::mint`],
//! in this process's memory ([`Secret`] and [`zeroize`] wipe it). It is
//! never written to a file, an environment variable, a log line or a child
//! process: the signing is done in-process.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;

use crate::aws_credentials::{
    AwsCredentialProvider, AwsCredentials, AwsEnvironment, DEFAULT_REGION,
    container_credentials_configured, profile_configured, resolve_container, resolve_imds,
    resolve_profile,
};
use crate::aws_provisioner::{
    AwsProvisionerCredential, DEFAULT_CREDENTIAL_NAME, ProvisionerError, ProvisionerMaterial,
    ProvisionerStore, find_provisioner_credential,
};
use crate::aws_query::{
    CallCredentials, QueryCall, QueryError, QueryService, execute, parse_sts_credentials,
};
use crate::aws_roles_anywhere::{CreateSessionRequest, X509Identity, create_session};
use crate::aws_rotation::{RotationOptions, RotationOutcome, rotate_static_key};
// The tag whose value narrows a session: `<prefix>run`.
use crate::aws_tags::RUN_TAG;
use crate::creds::{CredentialSource, CredentialsError};

/// The cloud identifier used in credential errors.
const CLOUD_ID: &str = "aws-ec2";

/// The longest session AWC-AREQ2 allows, in seconds.
pub const MAX_SESSION_SECONDS: u32 = 3600;

/// The shortest session STS accepts.
pub const MIN_SESSION_SECONDS: u32 = 900;

/// `credential.rotate_after_days` when none is configured: a vault static key
/// older than this is rotated at mint time. Thirty days bounds how long a
/// stale copy of the key (a backup, a retired device) stays useful to a month
/// at the price of one rotation (five IAM calls) per period.
pub const DEFAULT_ROTATE_AFTER_DAYS: u32 = 30;

/// The tag-key prefix when none is configured (`tags.prefix`).
pub const DEFAULT_TAG_PREFIX: &str = "ah:";

/// STS limits the packed session policy to 2048 characters
/// (<https://docs.aws.amazon.com/STS/latest/APIReference/API_AssumeRole.html>).
const MAX_POLICY_CHARS: usize = 2048;

/// An access key id with its middle hidden (`AKIA…WXYZ`) for log lines. A key
/// id is an identifier, not a secret, but the launch's no-leak scan treats
/// the whole long-lived credential alike and the masked form still lets an
/// operator pick the key out of `aws iam list-access-keys`.
fn mask_key_id(id: &str) -> String {
    let chars: Vec<char> = id.chars().collect();
    if chars.len() <= 8 {
        return "…".to_string();
    }
    let head: String = chars[..4].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}…{tail}")
}

/// A credential source of AWC-AREQ2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AwsCredentialSource {
    /// An IAM user's access key in the vault, `AssumeRole` into the
    /// provisioner role.
    VaultStaticKey,
    /// A certificate and key in the vault, exchanged through Roles Anywhere.
    RolesAnywhere,
    /// A named shared profile, including SSO, `aws login` and
    /// `credential_process` profiles.
    Profile,
    /// An OIDC token, for CI with a federated identity.
    WebIdentity,
    /// The instance or task role of the host running `ah`.
    Ambient,
}

impl AwsCredentialSource {
    /// Every source, in the contract's order.
    pub const ALL: [Self; 5] = [
        Self::VaultStaticKey,
        Self::RolesAnywhere,
        Self::Profile,
        Self::WebIdentity,
        Self::Ambient,
    ];

    /// The `credential.source` spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::VaultStaticKey => "vault-static-key",
            Self::RolesAnywhere => "roles-anywhere",
            Self::Profile => "profile",
            Self::WebIdentity => "web-identity",
            Self::Ambient => "ambient",
        }
    }

    /// Parse a `credential.source` value (`_` and `-` are interchangeable).
    pub fn parse(text: &str) -> Option<Self> {
        let norm = text.trim().to_ascii_lowercase().replace('_', "-");
        Self::ALL.into_iter().find(|s| s.as_str() == norm)
    }
}

/// What `credential.source` selects: the new minting sources, the legacy
/// chain, or (no `[cloud.aws.credential]` table) the contract's default,
/// which depends on the vault.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialSelection {
    /// The chain of [`crate::aws_credentials::resolve`], no minting, selected
    /// explicitly (`env`, `file`, `imds`, `auto`).
    Legacy(CredentialSource),
    /// A source of AWC-AREQ2: a minted, narrowed, named session.
    Session(AwsCredentialSource),
    /// No `[cloud.aws.credential]` table: `vault-static-key` when the vault
    /// holds a credential of kind `aws-provisioner`, else the labelled legacy
    /// chain
    /// ([`AwsCredentialConfig::resolve_source`]).
    ContractDefault,
}

/// The resolved source's name in the launch log and the doctor when a host
/// has no `[cloud.aws.credential]` table and its vault holds no
/// `aws-provisioner` credential: the legacy chain (environment, shared files,
/// instance role), which mints no session and so does not meet AWC-AREQ2.
/// The text is stable: `ah cloud aws doctor` (AWP3) fails the credential
/// requirement on it.
pub const LEGACY_AMBIENT_LABEL: &str = "legacy-ambient (not contract-conformant)";

/// The source a launch actually uses, once the compatibility rule of
/// `credential.source` is applied ([`AwsCredentialConfig::resolve_source`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedCredentialSource {
    /// A minting source of AWC-AREQ2, configured or the contract's default.
    Session(AwsCredentialSource),
    /// A legacy value a `[cloud.aws.credential]` table names explicitly.
    Legacy(CredentialSource),
    /// No table and no vault credential: the legacy `auto` chain
    /// ([`LEGACY_AMBIENT_LABEL`]).
    LegacyAmbient,
}

impl ResolvedCredentialSource {
    /// The name the launch log and diagnostics print: the `credential.source`
    /// spelling, `legacy <value>` for an explicit legacy value, and
    /// [`LEGACY_AMBIENT_LABEL`] for the unconfigured fallback.
    pub fn label(self) -> &'static str {
        match self {
            Self::Session(source) => source.as_str(),
            Self::Legacy(CredentialSource::Env) => "legacy env",
            Self::Legacy(CredentialSource::File) => "legacy file",
            Self::Legacy(CredentialSource::InstanceMetadata) => "legacy imds",
            Self::Legacy(CredentialSource::Auto) => "legacy auto",
            Self::LegacyAmbient => LEGACY_AMBIENT_LABEL,
        }
    }

    /// Whether the launch acts through a minted session (AWC-AREQ2).
    pub fn mints_sessions(self) -> bool {
        matches!(self, Self::Session(_))
    }
}

impl CredentialSelection {
    /// Parse a `credential.source` value: one of the five sources, or a
    /// legacy value (`env`, `file`, `imds`, `auto`, …).
    pub fn parse(text: &str) -> Result<Self, String> {
        if let Some(source) = AwsCredentialSource::parse(text) {
            return Ok(Self::Session(source));
        }
        CredentialSource::parse(text.trim()).map(Self::Legacy).map_err(|_| {
            format!(
                "`{text}` is not a credential source (valid: vault-static-key, roles-anywhere, \
                 profile, web-identity, ambient, env, file, imds, auto)"
            )
        })
    }
}

/// `credential.roles-anywhere.*`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RolesAnywhereConfig {
    /// The trust anchor ARN; overrides the vault credential's.
    pub trust_anchor_arn: Option<String>,
    /// The profile ARN; overrides the vault credential's.
    pub profile_arn: Option<String>,
    /// The **entry role** the profile maps the certificate to. Required: it
    /// must be able to assume the provisioner role and differ from it.
    pub role_arn: Option<String>,
}

/// `credential.web-identity.*`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebIdentityConfig {
    /// The OIDC token file; defaults to `AWS_WEB_IDENTITY_TOKEN_FILE`.
    pub token_file: Option<PathBuf>,
    /// The role to assume; defaults to `credential.role-arn`, then
    /// `AWS_ROLE_ARN`.
    pub role_arn: Option<String>,
}

/// The `credential.*` parameters of the contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwsCredentialConfig {
    /// `credential.source`: `vault-static-key` when a `[cloud.aws.credential]`
    /// table names none, and [`CredentialSelection::ContractDefault`] when
    /// there is no table at all.
    pub selection: CredentialSelection,
    /// `credential.role-arn`: the provisioner role to assume. Falls back to
    /// the vault credential's `role_arn`.
    pub role_arn: Option<String>,
    /// `credential.vault-name`: an optional pin naming the vault credential
    /// to use. Without it the credential is found by its kind
    /// ([`crate::aws_provisioner::find_provisioner_credential`]); with it,
    /// that credential is used and must exist.
    pub vault_name: Option<String>,
    /// `credential.session-seconds`: 900 to 3600.
    pub session_seconds: u32,
    /// `credential.profile`: the profile for the `profile` source; defaults
    /// to `AWS_PROFILE`, then `default`.
    pub profile: Option<String>,
    /// `credential.region`: the region sessions are minted in; falls back to
    /// the vault credential's, then the environment's.
    pub region: Option<String>,
    /// `credential.roles-anywhere.*`.
    pub roles_anywhere: RolesAnywhereConfig,
    /// `credential.web-identity.*`.
    pub web_identity: WebIdentityConfig,
    /// `tags.prefix`: the tag-key prefix the session policy names.
    pub tag_prefix: String,
    /// `credential.rotate_after_days`: the `vault-static-key` source rotates
    /// the vault key at mint time when it is older than this many days
    /// (`rotated_at`, else `created_at`); `0` disables automatic rotation.
    pub rotate_after_days: u32,
}

impl Default for AwsCredentialConfig {
    fn default() -> Self {
        Self {
            selection: CredentialSelection::ContractDefault,
            role_arn: None,
            vault_name: None,
            session_seconds: MAX_SESSION_SECONDS,
            profile: None,
            region: None,
            roles_anywhere: RolesAnywhereConfig::default(),
            web_identity: WebIdentityConfig::default(),
            tag_prefix: DEFAULT_TAG_PREFIX.to_string(),
            rotate_after_days: DEFAULT_ROTATE_AFTER_DAYS,
        }
    }
}

/// The keys of `[cloud.aws.credential]` (kebab-case; `_` is accepted too).
pub const CREDENTIAL_CONFIG_KEYS: &[&str] = &[
    "source",
    "role-arn",
    "vault-name",
    "session-seconds",
    "rotate-after-days",
    "profile",
    "region",
    "roles-anywhere",
    "web-identity",
];

impl AwsCredentialConfig {
    /// Apply the compatibility rule of `credential.source` (the manager's
    /// decision of 2026-11-27): a configured source is used as configured;
    /// with no table, `vault-static-key` when `vault_holds_credential` (the
    /// vault holds the credential of kind `aws-provisioner` the launch uses,
    /// [`crate::aws_provisioner::find_provisioner_credential`]), else
    /// [`ResolvedCredentialSource::LegacyAmbient`].
    ///
    /// The vault is consulted before anything ambient on purpose: a host that
    /// also exports `AWS_ACCESS_KEY_ID` still launches through the vault
    /// credential's narrowed session.
    pub fn resolve_source(&self, vault_holds_credential: bool) -> ResolvedCredentialSource {
        match self.selection {
            CredentialSelection::Session(source) => ResolvedCredentialSource::Session(source),
            CredentialSelection::Legacy(source) => ResolvedCredentialSource::Legacy(source),
            CredentialSelection::ContractDefault if vault_holds_credential => {
                ResolvedCredentialSource::Session(AwsCredentialSource::VaultStaticKey)
            }
            CredentialSelection::ContractDefault => ResolvedCredentialSource::LegacyAmbient,
        }
    }

    /// Read `[cloud.aws.credential]`. Like the launch options, an unknown or
    /// mistyped key is an error naming it, so a typo never silently selects a
    /// different source. A null table is the default
    /// ([`CredentialSelection::ContractDefault`]).
    pub fn from_config_table(table: &serde_json::Value) -> Result<Self, String> {
        let mut config = Self::default();
        if table.is_null() {
            return Ok(config);
        }
        let map = table
            .as_object()
            .ok_or_else(|| format!("cloud.aws.credential must be a table, not {table}"))?;
        let norm = |key: &str| key.replace('_', "-");
        if let Some(unknown) =
            map.keys().find(|k| !CREDENTIAL_CONFIG_KEYS.contains(&norm(k).as_str()))
        {
            return Err(format!(
                "cloud.aws.credential.{unknown} is not a known key (known: {})",
                CREDENTIAL_CONFIG_KEYS.join(", ")
            ));
        }
        let get = |key: &str| {
            map.iter()
                .find(|(k, _)| norm(k) == key)
                .map(|(_, v)| v)
                .filter(|v| !v.is_null())
        };
        let string = |table_name: &str, v: &serde_json::Value| -> Result<Option<String>, String> {
            match v {
                serde_json::Value::String(s) if s.trim().is_empty() => Ok(None),
                serde_json::Value::String(s) => Ok(Some(s.trim().to_string())),
                other => Err(format!("{table_name} must be a string, not {other}")),
            }
        };
        let opt_string = |key: &str| -> Result<Option<String>, String> {
            match get(key) {
                None => Ok(None),
                Some(v) => string(&format!("cloud.aws.credential.{key}"), v),
            }
        };
        // A `[cloud.aws.credential]` table opts into the contract: without a
        // `source` it selects the contract's default, `vault-static-key`,
        // whatever the vault holds. Only the absence of the whole table
        // leaves the choice to the vault (`ContractDefault`).
        config.selection = match opt_string("source")? {
            Some(source) => CredentialSelection::parse(&source)
                .map_err(|e| format!("cloud.aws.credential.source: {e}"))?,
            None => CredentialSelection::Session(AwsCredentialSource::VaultStaticKey),
        };
        config.role_arn = opt_string("role-arn")?;
        config.vault_name = opt_string("vault-name")?;
        config.profile = opt_string("profile")?;
        config.region = opt_string("region")?;
        if let Some(v) = get("session-seconds") {
            let seconds = v
                .as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
                .ok_or_else(|| {
                    format!("cloud.aws.credential.session-seconds must be a number, not {v}")
                })?;
            config.session_seconds = validate_session_seconds(seconds)?;
        }
        if let Some(v) = get("rotate-after-days") {
            let days = v
                .as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
                .and_then(|d| u32::try_from(d).ok())
                .ok_or_else(|| {
                    format!(
                        "cloud.aws.credential.rotate-after-days must be a whole number of days \
                         (0 disables rotation), not {v}"
                    )
                })?;
            config.rotate_after_days = days;
        }
        let sub = |key: &str,
                   allowed: &[&str]|
         -> Result<Option<serde_json::Map<String, serde_json::Value>>, String> {
            let Some(v) = get(key) else { return Ok(None) };
            let m = v
                .as_object()
                .ok_or_else(|| format!("cloud.aws.credential.{key} must be a table, not {v}"))?;
            if let Some(bad) = m.keys().find(|k| !allowed.contains(&norm(k).as_str())) {
                return Err(format!(
                    "cloud.aws.credential.{key}.{bad} is not a known key (known: {})",
                    allowed.join(", ")
                ));
            }
            Ok(Some(m.iter().map(|(k, v)| (norm(k), v.clone())).collect()))
        };
        if let Some(m) = sub(
            "roles-anywhere",
            &["trust-anchor-arn", "profile-arn", "role-arn"],
        )? {
            let field = |k: &str| match m.get(k) {
                None | Some(serde_json::Value::Null) => Ok(None),
                Some(v) => string(&format!("cloud.aws.credential.roles-anywhere.{k}"), v),
            };
            config.roles_anywhere = RolesAnywhereConfig {
                trust_anchor_arn: field("trust-anchor-arn")?,
                profile_arn: field("profile-arn")?,
                role_arn: field("role-arn")?,
            };
        }
        if let Some(m) = sub("web-identity", &["token-file", "role-arn"])? {
            let field = |k: &str| match m.get(k) {
                None | Some(serde_json::Value::Null) => Ok(None),
                Some(v) => string(&format!("cloud.aws.credential.web-identity.{k}"), v),
            };
            config.web_identity = WebIdentityConfig {
                token_file: field("token-file")?.map(PathBuf::from),
                role_arn: field("role-arn")?,
            };
        }
        Ok(config)
    }
}

/// A session length: 900 to 3600 seconds.
pub fn validate_session_seconds(seconds: u64) -> Result<u32, String> {
    if seconds > u64::from(MAX_SESSION_SECONDS) {
        return Err(format!(
            "a session lasts at most {MAX_SESSION_SECONDS} seconds (AWC-AREQ2), not {seconds}"
        ));
    }
    if seconds < u64::from(MIN_SESSION_SECONDS) {
        return Err(format!(
            "STS sessions last at least {MIN_SESSION_SECONDS} seconds, not {seconds}"
        ));
    }
    Ok(seconds as u32)
}

/// The launch a session is minted for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwsSessionContext {
    /// The run id the session policy narrows to (the `ah:run` tag's value).
    pub run_id: String,
    /// The session the launch belongs to; the STS session is named after it.
    pub session_id: String,
}

/// Characters allowed in a run id, a session id and a tag prefix: those a
/// tag value and an IAM policy string may carry that cannot be read as a
/// policy variable (`${…}`) or a wildcard.
fn is_policy_safe(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 128
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.:/=+@-".contains(&b))
}

impl AwsSessionContext {
    /// A context for `run_id` and `session_id`.
    pub fn new(run_id: impl Into<String>, session_id: impl Into<String>) -> Result<Self, String> {
        let ctx = Self {
            run_id: run_id.into(),
            session_id: session_id.into(),
        };
        if !is_policy_safe(&ctx.run_id) {
            return Err(format!(
                "run id `{}` must be 1-128 characters of letters, digits and _.:/=+@- (no `$` or `*`)",
                ctx.run_id
            ));
        }
        if ctx.session_id.trim().is_empty() {
            return Err("the session id must not be empty".into());
        }
        Ok(ctx)
    }

    /// The context of one launch: `launch_id` is the launch's own stable id
    /// (the daemon passes its instance lease id, `lease-<bootstrap jti>`),
    /// and it is the run id, so the same launch always narrows to the same
    /// run tag, a retried create included. `session_id` names the STS
    /// session; a launch with no session is named after `launch_id`.
    pub fn for_launch(launch_id: &str, session_id: Option<&str>) -> Result<Self, String> {
        let session = session_id.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(launch_id);
        Self::new(launch_id, session)
    }

    /// A fresh context for an adapter built for no launch: the run id and
    /// the session are one random id. The adapter's own calls (image
    /// resolution, garbage collection, the reconciler's listings) mint with
    /// it; a launch mints with its own through
    /// [`crate::aws::AwsEc2Orchestrator::for_launch`].
    pub fn generate() -> Self {
        let id = uuid::Uuid::new_v4().simple().to_string();
        Self {
            run_id: format!("run-{}", &id[..16]),
            session_id: format!("session-{}", &id[16..]),
        }
    }

    /// The STS `RoleSessionName`: `ah-<session id>`, with characters STS
    /// does not accept replaced and the whole cut to 64
    /// (<https://docs.aws.amazon.com/STS/latest/APIReference/API_AssumeRole.html>).
    pub fn session_name(&self) -> String {
        let mut name: String = format!("ah-{}", self.session_id)
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || "+=,.@_-".contains(c) {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        name.truncate(64);
        name
    }
}

/// The session policy that narrows the provisioner role to one run
/// (AWC-AREQ2, AWC-AREQ4): the intersection of this document and the role's
/// own policy is what the session may do.
///
/// - **Creates** are allowed only with `<prefix>run=<run id>` in the request
///   (`aws:RequestTag`); the resources a launch merely references (image,
///   subnet, security group, key pair) cannot be tagged by the request and
///   are allowed as references only.
/// - **Tagging** (`ec2:CreateTags`) is allowed only as part of a create call
///   (the `ec2:CreateAction` key is present only then,
///   <https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/supported-iam-actions-tagging.html>),
///   so a stolen session cannot re-tag another run's resource as its own.
/// - **Changes and deletes** are allowed only on resources that already carry
///   the run tag (`aws:ResourceTag`).
/// - **Reads** are allowed everywhere: describe calls cannot be narrowed by
///   tag, and the budget, quota and pricing reads are account-wide.
///
/// The document is deliberately a subset of the reference provisioner
/// policy's actions; it can only narrow, never widen, the role.
pub fn session_policy(tag_prefix: &str, run_id: &str) -> Result<String, String> {
    if !is_policy_safe(tag_prefix) {
        return Err(format!(
            "tag prefix `{tag_prefix}` is not usable in a policy"
        ));
    }
    if !is_policy_safe(run_id) {
        return Err(format!("run id `{run_id}` is not usable in a policy"));
    }
    let request_tag = format!("aws:RequestTag/{tag_prefix}{RUN_TAG}");
    let resource_tag = format!("aws:ResourceTag/{tag_prefix}{RUN_TAG}");
    let policy = serde_json::json!({
        "Version": "2012-10-17",
        "Statement": [
            {
                "Sid": "CreateWithRunTag",
                "Effect": "Allow",
                "Action": [
                    "ec2:RunInstances", "ec2:CreateVolume", "ec2:CreateNetworkInterface",
                    "ec2:CreateSecurityGroup", "ec2:CreateKeyPair", "ec2:CreateSnapshot",
                    "ec2:CreateSnapshots", "ec2:CreateImage", "ec2:AllocateAddress"
                ],
                "Resource": "*",
                "Condition": {"StringEquals": {request_tag.clone(): run_id}}
            },
            {
                // Tagging only inside a create call: on its own, `CreateTags`
                // with this run's tag could adopt another run's resource
                // into this run and so reach it through `ChangeOwnRunOnly`.
                "Sid": "TagOnCreate",
                "Effect": "Allow",
                "Action": "ec2:CreateTags",
                "Resource": "*",
                "Condition": {
                    "StringEquals": {request_tag: run_id},
                    "Null": {"ec2:CreateAction": "false"}
                }
            },
            {
                "Sid": "ReferenceUntaggable",
                "Effect": "Allow",
                "Action": "ec2:RunInstances",
                "Resource": [
                    "arn:aws:ec2:*::image/*", "arn:aws:ec2:*:*:subnet/*",
                    "arn:aws:ec2:*:*:security-group/*", "arn:aws:ec2:*:*:key-pair/*"
                ]
            },
            {
                "Sid": "ChangeOwnRunOnly",
                "Effect": "Allow",
                "Action": [
                    "ec2:TerminateInstances", "ec2:StopInstances", "ec2:StartInstances",
                    "ec2:RebootInstances", "ec2:ModifyInstanceAttribute", "ec2:AttachVolume",
                    "ec2:DetachVolume", "ec2:DeleteVolume", "ec2:DeleteSecurityGroup",
                    "ec2:AuthorizeSecurityGroupIngress", "ec2:RevokeSecurityGroupIngress",
                    "ec2:DeleteKeyPair", "ec2:DeleteSnapshot", "ec2:DeregisterImage",
                    "ec2:DeleteNetworkInterface", "ec2:ReleaseAddress", "ec2:AssociateAddress",
                    "ec2:DisassociateAddress"
                ],
                "Resource": "*",
                "Condition": {"StringEquals": {resource_tag: run_id}}
            },
            {
                "Sid": "ReadAccountState",
                "Effect": "Allow",
                "Action": ["ec2:Describe*", "pricing:GetProducts", "servicequotas:GetServiceQuota",
                           "budgets:ViewBudget"],
                "Resource": "*"
            }
        ]
    })
    .to_string();
    if policy.chars().count() > MAX_POLICY_CHARS {
        return Err(format!(
            "the session policy is {} characters; STS allows {MAX_POLICY_CHARS}",
            policy.chars().count()
        ));
    }
    Ok(policy)
}

/// Mints the launch's session. Cheap to build; every network call and every
/// read of long-lived material happens in [`Self::mint`].
pub struct SessionMinter {
    source: AwsCredentialSource,
    config: AwsCredentialConfig,
    /// The vault credential the `vault-static-key` and `roles-anywhere`
    /// sources read, chosen at construction by
    /// [`crate::aws_provisioner::find_provisioner_credential`]; `None` for the
    /// sources that read no vault.
    vault_credential: Option<String>,
    context: AwsSessionContext,
    env: AwsEnvironment,
    store: Option<Arc<dyn ProvisionerStore>>,
    policy: String,
    rotation_options: RotationOptions,
    last_rotation: Mutex<Option<AutoRotation>>,
    /// The principal of the latest session STS minted (`AssumedRoleUser`'s
    /// ARN); `None` before the first mint and for a source that passes the
    /// identity's own credentials through unnarrowed.
    principal: Mutex<Option<String>>,
}

/// What the automatic rotation of the static key did at the latest mint that
/// found the key due (older than `credential.rotate_after_days`). A mint that
/// found the key young, or the parameter `0`, leaves it `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoRotation {
    /// The vault holds a new, verified key and the session was minted with it.
    Rotated {
        /// The key that was replaced.
        old_key_id: String,
        /// The key now in the vault.
        new_key_id: String,
        /// Whether the old key was deleted in IAM.
        old_key_deleted: bool,
        /// Why not, when it was not.
        cleanup_error: Option<String>,
    },
    /// The rotation failed. The old key stays in the vault and the session
    /// was minted with it.
    Failed {
        /// The key that is still in use.
        key_id: String,
        /// Its age in whole days.
        age_days: i64,
        /// The failure (never carries a secret).
        error: String,
    },
}

impl SessionMinter {
    /// Build a minter for `source`. Fails when the configuration cannot work
    /// at all (a source that needs the vault with no vault, a missing token
    /// file setting, a run id that cannot go in a policy). Nothing is read
    /// from the network. A vault source chooses its credential here
    /// ([`crate::aws_provisioner::find_provisioner_credential`]): it reads the
    /// kind of each AWS service credential in the vault, never keeps a
    /// secret, and fails when the vault holds none, several without
    /// `credential.vault-name`, or not the one `credential.vault-name` pins.
    pub fn new(
        source: AwsCredentialSource,
        config: AwsCredentialConfig,
        context: AwsSessionContext,
        env: AwsEnvironment,
        store: Option<Arc<dyn ProvisionerStore>>,
    ) -> Result<Self, CredentialsError> {
        let fail = |detail: String| CredentialsError::Mint {
            cloud: CLOUD_ID,
            credential_source: source.as_str().to_string(),
            detail,
        };
        let policy = session_policy(&config.tag_prefix, &context.run_id).map_err(&fail)?;
        validate_session_seconds(u64::from(config.session_seconds)).map_err(&fail)?;
        let mut vault_credential = None;
        match source {
            AwsCredentialSource::VaultStaticKey | AwsCredentialSource::RolesAnywhere => {
                let Some(store) = store.as_ref() else {
                    return Err(fail(format!(
                        "the `{}` source reads the {} credential from the vault, and no \
                         unlocked vault was given",
                        source.as_str(),
                        config
                            .vault_name
                            .as_ref()
                            .map_or_else(|| "aws-provisioner".to_string(), |n| format!("`{n}`"))
                    )));
                };
                let name =
                    find_provisioner_credential(store.as_ref(), config.vault_name.as_deref())
                        .map_err(|e| fail(e.to_string()))?
                        .ok_or_else(|| {
                            fail(format!(
                                "the vault holds no aws-provisioner credential (add one with `ah \
                             credentials aws add {DEFAULT_CREDENTIAL_NAME}` or `ah credentials \
                             push --kind aws-provisioner --account <label> --from-stdin`)"
                            ))
                        })?;
                vault_credential = Some(name);
            }
            AwsCredentialSource::WebIdentity => {
                if config.web_identity.token_file.is_none() && env.web_identity_token_file.is_none()
                {
                    return Err(fail(
                        "no token file: set credential.web-identity.token-file or \
                         AWS_WEB_IDENTITY_TOKEN_FILE"
                            .into(),
                    ));
                }
                if web_identity_role(&config, &env).is_none() {
                    return Err(fail(
                        "no role: set credential.web-identity.role-arn, credential.role-arn or \
                         AWS_ROLE_ARN"
                            .into(),
                    ));
                }
            }
            AwsCredentialSource::Profile => {
                let mut env = env.clone();
                if let Some(p) = &config.profile {
                    env.profile = Some(p.clone());
                }
                profile_configured(&env).map_err(&fail)?;
            }
            AwsCredentialSource::Ambient => {
                if !(container_credentials_configured(&env)
                    || (!env.imds_disabled && (env.imds_endpoint.is_some() || env.on_ec2)))
                {
                    return Err(fail(
                        "this host has neither container credentials nor an EC2 instance role"
                            .into(),
                    ));
                }
            }
        }
        Ok(Self {
            source,
            config,
            vault_credential,
            context,
            env,
            store,
            policy,
            rotation_options: RotationOptions::default(),
            last_rotation: Mutex::new(None),
            principal: Mutex::new(None),
        })
    }

    /// A minter for another launch: the same source, parameters, environment
    /// and vault, with the session named after `context` and the session
    /// policy narrowed to its run id. Like [`Self::new`], it reads nothing
    /// and calls nothing.
    pub fn for_launch(&self, context: AwsSessionContext) -> Result<Self, CredentialsError> {
        let policy = session_policy(&self.config.tag_prefix, &context.run_id)
            .map_err(|detail| self.fail(detail))?;
        Ok(Self {
            source: self.source,
            config: self.config.clone(),
            vault_credential: self.vault_credential.clone(),
            context,
            env: self.env.clone(),
            store: self.store.clone(),
            policy,
            rotation_options: self.rotation_options.clone(),
            last_rotation: Mutex::new(None),
            principal: Mutex::new(None),
        })
    }

    /// The launch this minter mints for.
    pub fn context(&self) -> &AwsSessionContext {
        &self.context
    }

    /// Change how a rotation verifies its replacement key (the number of
    /// STS tries and the pause between them). The defaults suit real IAM,
    /// whose new keys take seconds to propagate.
    pub fn with_rotation_options(mut self, options: RotationOptions) -> Self {
        self.rotation_options = options;
        self
    }

    /// What the automatic rotation did at the latest mint that found the key
    /// due; `None` when no mint found it due.
    pub fn last_auto_rotation(&self) -> Option<AutoRotation> {
        self.last_rotation.lock().ok().and_then(|g| g.clone())
    }

    /// Rotate the vault's static key when it is older than
    /// `credential.rotate_after_days` (AWC-AREQ2, "Automatic rotation at mint
    /// time"). Never fails the mint: a rotation that does not complete keeps
    /// the old key in the vault and logs a warning, and the caller mints with
    /// the old key, which still works.
    fn rotate_if_due(&self) {
        let days = self.config.rotate_after_days;
        if days == 0 {
            return;
        }
        let (Some(store), Some(name)) = (self.store.as_ref(), self.vault_credential.as_deref())
        else {
            return;
        };
        let credential = match store.load(name) {
            Ok(c) => c,
            // `mint_static_key` loads the credential next and reports it.
            Err(_) => return,
        };
        if !matches!(credential.material, ProvisionerMaterial::StaticKey { .. }) {
            return;
        }
        let now = Utc::now();
        let age = now - credential.metadata.last_change();
        if age <= chrono::Duration::days(i64::from(days)) {
            return;
        }
        let key_id = credential.metadata.key_id.clone();
        let age_days = age.num_days();
        let outcome =
            rotate_static_key(store.as_ref(), name, now, &self.env, &self.rotation_options);
        let result = match outcome {
            Ok(RotationOutcome::Rotated {
                old_key_id,
                new_key_id,
                old_key_deleted,
                cleanup_error,
            }) => {
                tracing::info!(
                    old_key = %mask_key_id(&old_key_id),
                    new_key = %mask_key_id(&new_key_id),
                    age_days,
                    "rotated the aws-provisioner static key (older than {days} days)"
                );
                if let Some(error) = &cleanup_error {
                    tracing::warn!(
                        old_key = %mask_key_id(&old_key_id),
                        "the old aws-provisioner key could not be deleted in IAM and remains \
                         valid until it is: {error}"
                    );
                }
                AutoRotation::Rotated {
                    old_key_id,
                    new_key_id,
                    old_key_deleted,
                    cleanup_error,
                }
            }
            // The entry changed since `now` (another device rotated it): fine.
            Ok(RotationOutcome::NotNeeded { .. }) => return,
            Err(e) => {
                let masked = mask_key_id(&key_id);
                tracing::warn!(
                    key = %masked,
                    age_days,
                    "automatic rotation failed: the aws-provisioner key {masked} is {age_days} \
                     days old (limit {days}) and was NOT replaced; this launch proceeds with the \
                     old key. Fix the cause and run `ah credentials aws rotate`: {e}"
                );
                AutoRotation::Failed {
                    key_id,
                    age_days,
                    error: e.to_string(),
                }
            }
        };
        if let Ok(mut guard) = self.last_rotation.lock() {
            *guard = Some(result);
        }
    }

    /// The principal of the session this minter minted last: the
    /// `AssumedRoleUser` ARN STS returned
    /// (`arn:aws:sts::<account>:assumed-role/<role>/ah-<session>`). It is the
    /// value of the `ah:owner` tag (AWC-AREQ4, "the minting principal").
    /// `None` before the first mint, and for `profile` and `ambient` without
    /// `credential.role-arn`, which pass the identity's own credentials
    /// through without an `AssumeRole`.
    pub fn principal(&self) -> Option<String> {
        self.principal.lock().ok().and_then(|g| g.clone())
    }

    /// The source this minter uses.
    pub fn source(&self) -> AwsCredentialSource {
        self.source
    }

    /// The session policy every minted session carries.
    pub fn policy(&self) -> &str {
        &self.policy
    }

    fn fail(&self, detail: impl Into<String>) -> CredentialsError {
        CredentialsError::Mint {
            cloud: CLOUD_ID,
            credential_source: self.source.as_str().to_string(),
            detail: detail.into(),
        }
    }

    fn query_failure(&self, what: &str, err: QueryError) -> CredentialsError {
        self.fail(format!("{what}: {err}"))
    }

    fn load_credential(&self) -> Result<AwsProvisionerCredential, CredentialsError> {
        let store = self.store.as_ref().ok_or_else(|| self.fail("no vault was given"))?;
        let name = self
            .vault_credential
            .as_deref()
            .ok_or_else(|| self.fail("no vault credential was chosen for this source"))?;
        store.load(name).map_err(|e: ProvisionerError| self.fail(e.to_string()))
    }

    /// The region sessions are minted and signed in.
    fn region(&self, vault_region: Option<&str>) -> String {
        self.config
            .region
            .clone()
            .or_else(|| vault_region.map(str::to_string))
            .or_else(|| self.env.region.clone())
            .unwrap_or_else(|| DEFAULT_REGION.to_string())
    }

    /// Mint one session. Each call is a fresh STS exchange.
    pub fn mint(&self) -> Result<AwsCredentials, CredentialsError> {
        let session = match self.source {
            AwsCredentialSource::VaultStaticKey => self.mint_static_key()?,
            AwsCredentialSource::RolesAnywhere => self.mint_roles_anywhere()?,
            AwsCredentialSource::Profile => self.mint_profile()?,
            AwsCredentialSource::WebIdentity => self.mint_web_identity()?,
            AwsCredentialSource::Ambient => self.mint_ambient()?,
        };
        tracing::info!(
            source = self.source.as_str(),
            session_name = %self.context.session_name(),
            run = %self.context.run_id,
            access_key_id = %session.access_key_id,
            expires = ?session.expiration,
            "minted an AWS session"
        );
        Ok(session)
    }

    fn mint_static_key(&self) -> Result<AwsCredentials, CredentialsError> {
        // Before the session is minted, so it is minted with the new key.
        self.rotate_if_due();
        let credential = self.load_credential()?;
        let ProvisionerMaterial::StaticKey {
            access_key_id,
            secret_access_key,
        } = &credential.material
        else {
            return Err(self.fail(format!(
                "credential `{}` holds a certificate; select `roles-anywhere` for it",
                credential.name
            )));
        };
        let role = self
            .config
            .role_arn
            .clone()
            .unwrap_or_else(|| credential.metadata.role_arn.clone());
        let region = self.region(Some(&credential.metadata.region));
        self.assume_role(
            CallCredentials {
                access_key_id,
                secret_access_key: secret_access_key.expose(),
                session_token: None,
            },
            &role,
            &region,
        )
    }

    fn mint_roles_anywhere(&self) -> Result<AwsCredentials, CredentialsError> {
        let credential = self.load_credential()?;
        let ProvisionerMaterial::Certificate {
            certificate_pem,
            trust_anchor_arn,
            profile_arn,
            private_key_pem,
        } = &credential.material
        else {
            return Err(self.fail(format!(
                "credential `{}` holds an access key; select `vault-static-key` for it",
                credential.name
            )));
        };
        let provisioner_role = self
            .config
            .role_arn
            .clone()
            .unwrap_or_else(|| credential.metadata.role_arn.clone());
        let entry_role = self.config.roles_anywhere.role_arn.clone().ok_or_else(|| {
            self.fail(
                "credential.roles-anywhere.role-arn is not set: CreateSession carries no session \
                 policy, so the certificate must map to an entry role that assumes the \
                 provisioner role",
            )
        })?;
        if entry_role == provisioner_role {
            return Err(self.fail(format!(
                "the Roles Anywhere role and the provisioner role are both {provisioner_role}: \
                 the session could not be narrowed to the run tag"
            )));
        }
        let region = self.region(Some(&credential.metadata.region));
        let identity = X509Identity::from_pem(certificate_pem, private_key_pem)
            .map_err(|e| self.fail(e.to_string()))?;
        let endpoint = self
            .env
            .endpoint_roles_anywhere
            .clone()
            .unwrap_or_else(|| format!("https://rolesanywhere.{region}.amazonaws.com"));
        let entry = create_session(
            &identity,
            &CreateSessionRequest {
                endpoint: &endpoint,
                region: &region,
                trust_anchor_arn: self
                    .config
                    .roles_anywhere
                    .trust_anchor_arn
                    .as_deref()
                    .unwrap_or(trust_anchor_arn),
                profile_arn: self
                    .config
                    .roles_anywhere
                    .profile_arn
                    .as_deref()
                    .unwrap_or(profile_arn),
                role_arn: &entry_role,
                duration_seconds: self.config.session_seconds,
            },
        )
        .map_err(|e| {
            self.fail(format!(
                "exchanging the certificate for a session of {entry_role}: {e}"
            ))
        })?;
        self.assume_role(
            CallCredentials {
                access_key_id: &entry.access_key_id,
                secret_access_key: &entry.secret_access_key,
                session_token: Some(&entry.session_token),
            },
            &provisioner_role,
            &region,
        )
    }

    fn mint_profile(&self) -> Result<AwsCredentials, CredentialsError> {
        let mut env = self.env.clone();
        if let Some(profile) = &self.config.profile {
            env.profile = Some(profile.clone());
        }
        let (base, _) = resolve_profile(&env)
            .map_err(|e| self.fail(format!("profile `{}`: {e}", env.profile_name())))?;
        self.narrow_or_pass(base)
    }

    fn mint_ambient(&self) -> Result<AwsCredentials, CredentialsError> {
        let resolved = if container_credentials_configured(&self.env) {
            resolve_container(&self.env)
        } else {
            resolve_imds(&self.env)
        };
        let (base, _) = resolved.map_err(|e| self.fail(e.to_string()))?;
        self.narrow_or_pass(base)
    }

    /// Assume `credential.role-arn` with `base` when it is set; otherwise
    /// use `base` as it is, and say that the session is not narrowed.
    fn narrow_or_pass(&self, base: AwsCredentials) -> Result<AwsCredentials, CredentialsError> {
        let Some(role) = self.config.role_arn.clone() else {
            tracing::warn!(
                source = self.source.as_str(),
                "credential.role-arn is not set: the session is the identity's own, neither \
                 narrowed to the run tag nor named after the session"
            );
            return Ok(base);
        };
        let region = self.region(Some(&base.region));
        self.assume_role(
            CallCredentials {
                access_key_id: &base.access_key_id,
                secret_access_key: &base.secret_access_key,
                session_token: base.session_token.as_deref(),
            },
            &role,
            &region,
        )
    }

    fn mint_web_identity(&self) -> Result<AwsCredentials, CredentialsError> {
        let token_file = self
            .config
            .web_identity
            .token_file
            .clone()
            .or_else(|| self.env.web_identity_token_file.clone())
            .ok_or_else(|| self.fail("no web identity token file"))?;
        let token = std::fs::read_to_string(&token_file).map_err(|e| {
            self.fail(format!(
                "reading the token file {}: {e}",
                token_file.display()
            ))
        })?;
        let token = token.trim();
        if token.is_empty() {
            return Err(self.fail(format!("the token file {} is empty", token_file.display())));
        }
        let role = web_identity_role(&self.config, &self.env)
            .ok_or_else(|| self.fail("no role to assume"))?;
        let region = self.region(None);
        let params = vec![
            ("RoleArn".to_string(), role.clone()),
            ("RoleSessionName".to_string(), self.context.session_name()),
            ("WebIdentityToken".to_string(), token.to_string()),
            (
                "DurationSeconds".to_string(),
                self.config.session_seconds.to_string(),
            ),
            ("Policy".to_string(), self.policy.clone()),
        ];
        // The web identity token is the credential; the call itself is
        // unsigned (the caller has no AWS credentials yet).
        let body = execute(QueryCall::unsigned(
            QueryService::Sts,
            self.env.endpoint_sts.as_deref(),
            &region,
            "AssumeRoleWithWebIdentity",
            params,
        ))
        .map_err(|e| self.query_failure(&format!("AssumeRoleWithWebIdentity of {role}"), e))?;
        self.session_from_response(&body, &region)
    }

    /// `AssumeRole` into `role` with `creds`: the session named after the
    /// launch, one hour at most, narrowed by the session policy.
    fn assume_role(
        &self,
        creds: CallCredentials<'_>,
        role: &str,
        region: &str,
    ) -> Result<AwsCredentials, CredentialsError> {
        let params = vec![
            ("RoleArn".to_string(), role.to_string()),
            ("RoleSessionName".to_string(), self.context.session_name()),
            (
                "DurationSeconds".to_string(),
                self.config.session_seconds.to_string(),
            ),
            ("Policy".to_string(), self.policy.clone()),
        ];
        let body = execute(QueryCall::signed(
            QueryService::Sts,
            self.env.endpoint_sts.as_deref(),
            region,
            "AssumeRole",
            params,
            creds,
        ))
        .map_err(|e| self.query_failure(&format!("AssumeRole of {role}"), e))?;
        self.session_from_response(&body, region)
    }

    fn session_from_response(
        &self,
        body: &str,
        region: &str,
    ) -> Result<AwsCredentials, CredentialsError> {
        let sts = parse_sts_credentials(body)
            .map_err(|e| self.fail(format!("the STS response is unusable: {e}")))?;
        if let Ok(mut principal) = self.principal.lock() {
            *principal = sts.assumed_role_arn.clone();
        }
        Ok(AwsCredentials {
            access_key_id: sts.access_key_id,
            secret_access_key: sts.secret_access_key,
            session_token: Some(sts.session_token),
            region: region.to_string(),
            expiration: Some(sts.expiration),
        })
    }

    /// A provider that mints on the first request and again before each
    /// session expires. `margin` is how long before expiry (capped at a
    /// quarter of the session, so a short session is not re-minted per call).
    pub fn into_provider(self, margin: Duration) -> AwsCredentialProvider {
        Arc::new(self).provider(margin)
    }

    /// [`Self::into_provider`] for a minter that is shared.
    pub fn provider(self: Arc<Self>, margin: Duration) -> AwsCredentialProvider {
        let quarter = Duration::from_secs(u64::from(self.config.session_seconds) / 4);
        AwsCredentialProvider::minted(Arc::new(move || self.mint()), margin.min(quarter))
    }
}

/// The role a web-identity source assumes.
fn web_identity_role(config: &AwsCredentialConfig, env: &AwsEnvironment) -> Option<String> {
    config
        .web_identity
        .role_arn
        .clone()
        .or_else(|| config.role_arn.clone())
        .or_else(|| env.web_identity_role_arn.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_parse_with_either_separator_and_legacy_values_stay_legacy() {
        assert_eq!(
            AwsCredentialSource::parse("vault_static_key"),
            Some(AwsCredentialSource::VaultStaticKey)
        );
        assert_eq!(
            AwsCredentialSource::parse(" Roles-Anywhere "),
            Some(AwsCredentialSource::RolesAnywhere)
        );
        assert_eq!(
            CredentialSelection::parse("env").unwrap(),
            CredentialSelection::Legacy(CredentialSource::Env)
        );
        assert_eq!(
            CredentialSelection::parse("web-identity").unwrap(),
            CredentialSelection::Session(AwsCredentialSource::WebIdentity)
        );
        assert!(CredentialSelection::parse("vault").is_err());
    }

    #[test]
    fn config_table_is_strict_about_keys_and_the_session_bound() {
        let ok = AwsCredentialConfig::from_config_table(&serde_json::json!({
            "source": "roles_anywhere",
            "session_seconds": 1800,
            "roles-anywhere": {"role-arn": "arn:aws:iam::123456789012:role/entry"},
        }))
        .unwrap();
        assert_eq!(
            ok.selection,
            CredentialSelection::Session(AwsCredentialSource::RolesAnywhere)
        );
        assert_eq!(ok.session_seconds, 1800);
        assert_eq!(
            ok.roles_anywhere.role_arn.as_deref(),
            Some("arn:aws:iam::123456789012:role/entry")
        );
        let too_long =
            AwsCredentialConfig::from_config_table(&serde_json::json!({"session-seconds": 7200}))
                .unwrap_err();
        assert!(too_long.contains("at most 3600"), "{too_long}");
        let typo = AwsCredentialConfig::from_config_table(&serde_json::json!({"sorce": "profile"}))
            .unwrap_err();
        assert!(typo.contains("sorce"), "{typo}");
        assert_eq!(
            AwsCredentialConfig::from_config_table(&serde_json::Value::Null).unwrap(),
            AwsCredentialConfig::default()
        );
        // No table leaves the choice to the vault; a table without `source`
        // is the contract's default source whatever the vault holds.
        let no_table = AwsCredentialConfig::default();
        assert_eq!(no_table.selection, CredentialSelection::ContractDefault);
        assert_eq!(
            no_table.resolve_source(true),
            ResolvedCredentialSource::Session(AwsCredentialSource::VaultStaticKey)
        );
        assert_eq!(
            no_table.resolve_source(false),
            ResolvedCredentialSource::LegacyAmbient
        );
        assert_eq!(
            ResolvedCredentialSource::LegacyAmbient.label(),
            "legacy-ambient (not contract-conformant)"
        );
        let explicit_legacy =
            AwsCredentialConfig::from_config_table(&serde_json::json!({"source": "env"})).unwrap();
        assert_eq!(
            explicit_legacy.resolve_source(true),
            ResolvedCredentialSource::Legacy(CredentialSource::Env)
        );
        assert_eq!(
            AwsCredentialConfig::from_config_table(&serde_json::json!({"region": "eu-west-1"}))
                .unwrap()
                .selection,
            CredentialSelection::Session(AwsCredentialSource::VaultStaticKey)
        );
    }

    #[test]
    fn session_policy_names_the_run_tag_and_fits_the_sts_limit() {
        let policy = session_policy("ah:", "run-abc").unwrap();
        assert!(policy.chars().count() <= 2048, "{}", policy.len());
        let doc: serde_json::Value = serde_json::from_str(&policy).unwrap();
        let text = doc.to_string();
        assert!(text.contains("aws:RequestTag/ah:run") && text.contains("aws:ResourceTag/ah:run"));
        assert!(text.contains("run-abc"));
        // Tagging is allowed only inside a create call, never on its own (it
        // could adopt another run's resource into this run).
        let statements = doc["Statement"].as_array().unwrap();
        let tagging: Vec<_> = statements
            .iter()
            .filter(|st| {
                let action = &st["Action"];
                action == "ec2:CreateTags"
                    || action.as_array().is_some_and(|a| a.iter().any(|x| x == "ec2:CreateTags"))
            })
            .collect();
        assert_eq!(tagging.len(), 1, "{policy}");
        assert_eq!(
            tagging[0]["Condition"]["Null"]["ec2:CreateAction"], "false",
            "{policy}"
        );
        assert_eq!(
            tagging[0]["Condition"]["StringEquals"]["aws:RequestTag/ah:run"],
            "run-abc"
        );
        // A run id that could be read as a policy variable or wildcard is refused.
        assert!(session_policy("ah:", "${aws:username}").is_err());
        assert!(session_policy("ah:", "run-*").is_err());
    }

    #[test]
    fn session_name_is_derived_from_the_session_and_fits_sts() {
        let ctx = AwsSessionContext::new("run-1", "sess ion/42").unwrap();
        assert_eq!(ctx.session_name(), "ah-sess-ion-42");
        let long = AwsSessionContext::new("run-1", "x".repeat(200)).unwrap();
        assert_eq!(long.session_name().len(), 64);
    }
}
