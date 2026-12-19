// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AWS credential and region resolution for the EC2 adapter.
//!
//! The resolution order is the one `specs/Cloud-VM-Adapters.md` § "The
//! in-tree AWS EC2 adapter" / "Credentials" states, and follows the AWS SDKs'
//! standard chain
//! (<https://docs.aws.amazon.com/sdkref/latest/guide/standardized-credentials.html>):
//!
//! 1. **Environment**: `AWS_ACCESS_KEY_ID` + `AWS_SECRET_ACCESS_KEY` (+
//!    `AWS_SESSION_TOKEN`).
//! 2. **Shared profile** named by `AWS_PROFILE` (default `default`), from the
//!    shared credentials file (`AWS_SHARED_CREDENTIALS_FILE`, default
//!    `~/.aws/credentials`, sections `[name]`) and the shared config file
//!    (`AWS_CONFIG_FILE`, default `~/.aws/config`, sections `[profile name]`,
//!    and `[default]` for the default profile). Within the profile, in order:
//!    static keys; `credential_process`
//!    (<https://docs.aws.amazon.com/sdkref/latest/guide/feature-process-credentials.html>);
//!    and, for a profile the AWS CLI logs in to (`sso_session`,
//!    `sso_start_url` or `login_session`: `aws sso login`, `aws login`),
//!    `aws configure export-credentials --profile <name> --format process`,
//!    whose output is the same JSON document.
//! 3. **IMDSv2** (EC2 instance role): `PUT /latest/api/token`, then `GET
//!    /latest/meta-data/iam/security-credentials/[<role>]` with the token
//!    (<https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/instance-metadata-security-credentials.html>).
//!    `AWS_EC2_METADATA_SERVICE_ENDPOINT` overrides the endpoint and
//!    `AWS_EC2_METADATA_DISABLED=true` turns the source off.
//!
//! The region is `AWS_REGION`, else `AWS_DEFAULT_REGION`, else the profile's
//! `region` in the config file (a named profile's region is read from
//! `[profile name]` only — the `[name]` spelling is the credentials file's and
//! is not a config-file profile), else, for IMDS credentials, the instance's
//! placement region, else `us-east-1`.
//!
//! [`AwsCredentialProvider`] resolves the chain lazily, on the first request
//! (building the adapter does no network I/O), and again before temporary
//! credentials expire, rather than once when the daemon starts.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::Deserialize;

use crate::creds::{CredentialSource, CredentialsError};

/// The cloud identifier used in credential errors.
const CLOUD_ID: &str = "aws-ec2";

/// The region used when nothing names one.
pub const DEFAULT_REGION: &str = "us-east-1";

/// The IMDS endpoint on EC2.
pub const DEFAULT_IMDS_ENDPOINT: &str = "http://169.254.169.254";

/// How long before expiry credentials are resolved again. The AWS SDKs
/// refresh process and IMDS credentials in the same five-minute window.
pub const DEFAULT_REFRESH_MARGIN: Duration = Duration::from_secs(5 * 60);

/// How long a `credential_process` helper or the AWS CLI may run.
const PROCESS_TIMEOUT: Duration = Duration::from_secs(60);

/// IMDS calls are bounded tightly and made once, without retries: off EC2
/// nothing answers, and the chain must fail fast. One second for the
/// connection and for each response, the AWS SDKs' default
/// (<https://docs.aws.amazon.com/sdkref/latest/guide/feature-imds-client.html>).
const IMDS_TIMEOUT: Duration = Duration::from_secs(1);

/// AWS access-key credentials (key id + secret + optional session token).
#[derive(Clone)]
pub struct AwsCredentials {
    /// Access key id.
    pub access_key_id: String,
    /// Secret access key.
    pub secret_access_key: String,
    /// STS session token (set when using temporary credentials).
    pub session_token: Option<String>,
    /// Region (`us-east-1`, `eu-central-1`, …).
    pub region: String,
    /// When temporary credentials stop working; `None` for long-lived keys.
    pub expiration: Option<DateTime<Utc>>,
}

impl std::fmt::Debug for AwsCredentials {
    // The secret and the token never reach a log line.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AwsCredentials")
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"<redacted>")
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "<redacted>"),
            )
            .field("region", &self.region)
            .field("expiration", &self.expiration)
            .finish()
    }
}

/// Which concrete source produced a set of credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AwsCredentialOrigin {
    /// `AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY`.
    Environment,
    /// Static keys in the shared credentials or config file.
    ProfileKeys,
    /// The profile's `credential_process` helper.
    CredentialProcess,
    /// `aws configure export-credentials` for an AWS CLI login profile.
    ExportCredentials,
    /// The EC2 instance role through IMDSv2.
    InstanceMetadata,
    /// An ECS task role through the container credentials endpoint.
    ContainerCredentials,
    /// A short-lived STS session minted from a `credential.source`
    /// ([`crate::aws_session`]).
    MintedSession,
}

/// The inputs credential resolution reads. [`AwsEnvironment::from_process`]
/// captures them from the process; tests build one directly.
#[derive(Debug, Clone, Default)]
pub struct AwsEnvironment {
    /// `$HOME`.
    pub home: Option<PathBuf>,
    /// `AWS_PROFILE`.
    pub profile: Option<String>,
    /// `AWS_CONFIG_FILE`.
    pub config_file: Option<PathBuf>,
    /// `AWS_SHARED_CREDENTIALS_FILE`.
    pub credentials_file: Option<PathBuf>,
    /// `AWS_ACCESS_KEY_ID`.
    pub access_key_id: Option<String>,
    /// `AWS_SECRET_ACCESS_KEY`.
    pub secret_access_key: Option<String>,
    /// `AWS_SESSION_TOKEN`.
    pub session_token: Option<String>,
    /// `AWS_REGION`, else `AWS_DEFAULT_REGION`.
    pub region: Option<String>,
    /// `AWS_EC2_METADATA_SERVICE_ENDPOINT`.
    pub imds_endpoint: Option<String>,
    /// `AWS_EC2_METADATA_DISABLED=true`.
    pub imds_disabled: bool,
    /// The AWS CLI program (`aws`, found on `PATH`).
    pub aws_cli: Option<OsString>,
    /// Local evidence that this host is an EC2 instance
    /// ([`detect_ec2_host`]); with no endpoint override, the instance-role
    /// source counts as configured only then.
    pub on_ec2: bool,
    /// `AWS_WEB_IDENTITY_TOKEN_FILE`: the OIDC token a web-identity source
    /// exchanges ([`crate::aws_session`]).
    pub web_identity_token_file: Option<PathBuf>,
    /// `AWS_ROLE_ARN`: the role a web-identity source assumes.
    pub web_identity_role_arn: Option<String>,
    /// `AWS_CONTAINER_CREDENTIALS_RELATIVE_URI`: an ECS task role's path on
    /// the container credentials endpoint
    /// (<https://docs.aws.amazon.com/AmazonECS/latest/developerguide/task-iam-roles.html>).
    pub container_relative_uri: Option<String>,
    /// `AWS_CONTAINER_CREDENTIALS_FULL_URI`.
    pub container_full_uri: Option<String>,
    /// `AWS_CONTAINER_AUTHORIZATION_TOKEN`.
    pub container_auth_token: Option<String>,
    /// `AWS_ENDPOINT_URL_STS`: a service endpoint override, the AWS SDKs'
    /// standard variable
    /// (<https://docs.aws.amazon.com/sdkref/latest/guide/feature-ss-endpoints.html>).
    pub endpoint_sts: Option<String>,
    /// `AWS_ENDPOINT_URL_IAM`.
    pub endpoint_iam: Option<String>,
    /// `AWS_ENDPOINT_URL_ROLESANYWHERE`.
    pub endpoint_roles_anywhere: Option<String>,
}

impl AwsEnvironment {
    /// Capture the resolution inputs from the process environment.
    pub fn from_process() -> Self {
        // Through the server's snapshot of its secrets
        // (`ah_proc_contain::server_secrets::var`): in a server, the ones the
        // list names (the container credentials' token) are taken out of the
        // environment at start-up, and a plain read would find nothing.
        let var = |name: &str| {
            ah_proc_contain::server_secrets::var(name).ok().filter(|v| !v.trim().is_empty())
        };
        Self {
            home: std::env::var_os("HOME").map(PathBuf::from),
            profile: var("AWS_PROFILE"),
            config_file: var("AWS_CONFIG_FILE").map(PathBuf::from),
            credentials_file: var("AWS_SHARED_CREDENTIALS_FILE").map(PathBuf::from),
            access_key_id: var("AWS_ACCESS_KEY_ID"),
            secret_access_key: var("AWS_SECRET_ACCESS_KEY"),
            session_token: var("AWS_SESSION_TOKEN"),
            region: var("AWS_REGION").or_else(|| var("AWS_DEFAULT_REGION")),
            imds_endpoint: var("AWS_EC2_METADATA_SERVICE_ENDPOINT"),
            imds_disabled: var("AWS_EC2_METADATA_DISABLED")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("true")),
            aws_cli: None,
            on_ec2: detect_ec2_host(),
            web_identity_token_file: var("AWS_WEB_IDENTITY_TOKEN_FILE").map(PathBuf::from),
            web_identity_role_arn: var("AWS_ROLE_ARN"),
            container_relative_uri: var("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI"),
            container_full_uri: var("AWS_CONTAINER_CREDENTIALS_FULL_URI"),
            container_auth_token: var("AWS_CONTAINER_AUTHORIZATION_TOKEN"),
            endpoint_sts: var("AWS_ENDPOINT_URL_STS"),
            endpoint_iam: var("AWS_ENDPOINT_URL_IAM"),
            endpoint_roles_anywhere: var("AWS_ENDPOINT_URL_ROLESANYWHERE"),
        }
    }

    /// The profile name in effect.
    pub fn profile_name(&self) -> &str {
        self.profile.as_deref().unwrap_or("default")
    }

    pub(crate) fn config_path(&self) -> Option<PathBuf> {
        self.config_file
            .clone()
            .or_else(|| self.home.as_ref().map(|h| h.join(".aws").join("config")))
    }

    fn credentials_path(&self) -> Option<PathBuf> {
        self.credentials_file
            .clone()
            .or_else(|| self.home.as_ref().map(|h| h.join(".aws").join("credentials")))
    }

    pub(crate) fn aws_cli_program(&self) -> OsString {
        self.aws_cli.clone().unwrap_or_else(|| OsString::from("aws"))
    }
}

fn not_configured(kind: CredentialSource, detail: impl Into<String>) -> CredentialsError {
    CredentialsError::SourceNotConfigured {
        cloud: CLOUD_ID,
        kind,
        detail: detail.into(),
    }
}

/// Resolve credentials from `source` (or the whole chain for `Auto`).
pub fn resolve(
    env: &AwsEnvironment,
    source: CredentialSource,
) -> Result<(AwsCredentials, AwsCredentialOrigin), CredentialsError> {
    let chain = match source {
        CredentialSource::Auto => vec![
            CredentialSource::Env,
            CredentialSource::File,
            CredentialSource::InstanceMetadata,
        ],
        other => vec![other],
    };
    let mut details = Vec::new();
    for s in &chain {
        let r = match s {
            CredentialSource::Env => resolve_env(env),
            CredentialSource::File => resolve_profile(env),
            CredentialSource::InstanceMetadata => resolve_imds(env),
            CredentialSource::Auto => continue,
        };
        match r {
            Ok(found) => return Ok(found),
            // A source that is configured but broken (a helper that fails, a
            // malformed document) is reported as itself: falling through to
            // the next source would hide a misconfiguration behind other
            // credentials.
            Err(err @ CredentialsError::Parse(_)) => return Err(err),
            Err(err @ CredentialsError::Io(_)) => return Err(err),
            Err(err) => details.push(err.to_string()),
        }
    }
    if chain.len() == 1 {
        return Err(not_configured(chain[0], details.join("; ")));
    }
    tracing::debug!(tried = ?details, "no AWS credential source resolved");
    Err(CredentialsError::Missing {
        cloud: CLOUD_ID,
        tried: chain,
    })
}

/// The environment source.
pub fn resolve_env(
    env: &AwsEnvironment,
) -> Result<(AwsCredentials, AwsCredentialOrigin), CredentialsError> {
    let key = env
        .access_key_id
        .clone()
        .ok_or_else(|| not_configured(CredentialSource::Env, "AWS_ACCESS_KEY_ID not set"))?;
    let secret = env
        .secret_access_key
        .clone()
        .ok_or_else(|| not_configured(CredentialSource::Env, "AWS_SECRET_ACCESS_KEY not set"))?;
    Ok((
        AwsCredentials {
            access_key_id: key,
            secret_access_key: secret,
            session_token: env.session_token.clone(),
            region: region_for(env, None),
            expiration: None,
        },
        AwsCredentialOrigin::Environment,
    ))
}

/// The shared-profile source: static keys, `credential_process`, or the AWS
/// CLI's `export-credentials` for a login profile.
pub fn resolve_profile(
    env: &AwsEnvironment,
) -> Result<(AwsCredentials, AwsCredentialOrigin), CredentialsError> {
    let profile = env.profile_name().to_string();
    let creds_section = env
        .credentials_path()
        .map(|p| ini_section(&p, &profile))
        .transpose()?
        .flatten()
        .unwrap_or_default();
    let config_section = env
        .config_path()
        .map(|p| config_profile_section(&p, &profile))
        .transpose()?
        .flatten();
    let config_map = config_section.clone().unwrap_or_default();
    let config_region = config_map.get("region").cloned().filter(|r| !r.is_empty());

    if creds_section.is_empty() && config_section.is_none() {
        return Err(not_configured(
            CredentialSource::File,
            format!("profile `{profile}` not found in the shared credentials or config file"),
        ));
    }

    // Static keys: the credentials file first, then the config file.
    for section in [&creds_section, &config_map] {
        if let (Some(key), Some(secret)) = (
            section.get("aws_access_key_id"),
            section.get("aws_secret_access_key"),
        ) {
            return Ok((
                AwsCredentials {
                    access_key_id: key.clone(),
                    secret_access_key: secret.clone(),
                    session_token: section.get("aws_session_token").cloned(),
                    region: region_for(env, config_region.as_deref()),
                    expiration: None,
                },
                AwsCredentialOrigin::ProfileKeys,
            ));
        }
    }

    if let Some(command) = creds_section
        .get("credential_process")
        .or_else(|| config_map.get("credential_process"))
    {
        let argv = split_command_line(command).map_err(|e| {
            CredentialsError::Parse(format!("profile `{profile}` credential_process: {e}"))
        })?;
        let (program, args) = argv.split_first().ok_or_else(|| {
            CredentialsError::Parse(format!("profile `{profile}` credential_process is empty"))
        })?;
        let mut cmd = Command::new(program);
        cmd.args(args);
        let doc = run_process_credentials(cmd, "credential_process")?;
        return Ok((
            doc.into_credentials(region_for(env, config_region.as_deref())),
            AwsCredentialOrigin::CredentialProcess,
        ));
    }

    // A profile the AWS CLI logs in to (IAM Identity Center or `aws login`):
    // the CLI holds the session and hands out its current credentials.
    let login_keys = ["sso_session", "sso_start_url", "login_session"];
    if login_keys.iter().any(|k| config_map.contains_key(*k)) {
        let mut cmd = Command::new(env.aws_cli_program());
        cmd.args([
            "configure",
            "export-credentials",
            "--profile",
            &profile,
            "--format",
            "process",
        ]);
        let doc = run_process_credentials(cmd, "aws configure export-credentials")?;
        return Ok((
            doc.into_credentials(region_for(env, config_region.as_deref())),
            AwsCredentialOrigin::ExportCredentials,
        ));
    }

    Err(not_configured(
        CredentialSource::File,
        format!(
            "profile `{profile}` has no aws_access_key_id/aws_secret_access_key, no \
             credential_process and no AWS CLI login (sso_session, sso_start_url, login_session)"
        ),
    ))
}

/// The region from the environment, else the profile's, else the default.
pub(crate) fn region_for(env: &AwsEnvironment, profile_region: Option<&str>) -> String {
    env.region
        .clone()
        .or_else(|| profile_region.map(str::to_string))
        .unwrap_or_else(|| DEFAULT_REGION.to_string())
}

/// The JSON document a `credential_process` helper (and `aws configure
/// export-credentials --format process`) prints.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ProcessCredentials {
    version: u32,
    access_key_id: String,
    secret_access_key: String,
    #[serde(default)]
    session_token: Option<String>,
    #[serde(default)]
    expiration: Option<String>,
}

impl ProcessCredentials {
    fn into_credentials(self, region: String) -> AwsCredentials {
        AwsCredentials {
            access_key_id: self.access_key_id,
            secret_access_key: self.secret_access_key,
            session_token: self.session_token.filter(|t| !t.is_empty()),
            region,
            expiration: self
                .expiration
                .and_then(|e| DateTime::parse_from_rfc3339(&e).ok())
                .map(|e| e.with_timezone(&Utc)),
        }
    }
}

/// Run a process-credentials helper and parse its output.
fn run_process_credentials(
    mut cmd: Command,
    what: &str,
) -> Result<ProcessCredentials, CredentialsError> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| CredentialsError::Parse(format!("{what}: could not start: {e}")))?;
    // Drain both pipes on their own threads so a chatty helper cannot block
    // on a full pipe while we wait for it.
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let out_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(s) = stdout.as_mut() {
            let _ = std::io::Read::read_to_end(s, &mut buf);
        }
        buf
    });
    let err_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(s) = stderr.as_mut() {
            let _ = std::io::Read::read_to_end(s, &mut buf);
        }
        buf
    });
    let deadline = Instant::now() + PROCESS_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(CredentialsError::Parse(format!(
                    "{what}: did not finish within {}s",
                    PROCESS_TIMEOUT.as_secs()
                )));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(CredentialsError::Io(e)),
        }
    };
    let stdout = out_reader.join().unwrap_or_default();
    let stderr = err_reader.join().unwrap_or_default();
    if !status.success() {
        // The helper's stderr explains the failure (an expired login, a
        // missing profile); its stdout may hold secrets and is not quoted.
        let reason = String::from_utf8_lossy(&stderr);
        let reason: String = reason.trim().chars().take(500).collect();
        return Err(CredentialsError::Parse(format!(
            "{what} exited with {status}: {reason}"
        )));
    }
    let doc: ProcessCredentials = serde_json::from_slice(&stdout).map_err(|e| {
        CredentialsError::Parse(format!("{what}: output is not the documented JSON: {e}"))
    })?;
    if doc.version != 1 {
        return Err(CredentialsError::Parse(format!(
            "{what}: unsupported Version {} (expected 1)",
            doc.version
        )));
    }
    if let Some(raw) = &doc.expiration {
        if DateTime::parse_from_rfc3339(raw).is_err() {
            return Err(CredentialsError::Parse(format!(
                "{what}: Expiration `{raw}` is not an RFC 3339 timestamp"
            )));
        }
    }
    Ok(doc)
}

/// Split a `credential_process` command line into words, the way the AWS
/// CLI does on POSIX (shell-style quoting, no shell): whitespace separates
/// words, single quotes are literal, double quotes allow `\"` and `\\`, and a
/// backslash outside quotes escapes the next character.
pub fn split_command_line(line: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(ch) => cur.push(ch),
                        None => return Err("unterminated single quote".into()),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(ch @ ('"' | '\\' | '$' | '`')) => cur.push(ch),
                            Some(ch) => {
                                cur.push('\\');
                                cur.push(ch);
                            }
                            None => return Err("unterminated double quote".into()),
                        },
                        Some(ch) => cur.push(ch),
                        None => return Err("unterminated double quote".into()),
                    }
                }
            }
            '\\' => {
                in_word = true;
                match chars.next() {
                    Some(ch) => cur.push(ch),
                    None => return Err("trailing backslash".into()),
                }
            }
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            c => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    if in_word {
        words.push(cur);
    }
    Ok(words)
}

// ---------------------------------------------------------------------------
// INI files
// ---------------------------------------------------------------------------

/// An INI file's sections: name to (key to value).
type IniSections = BTreeMap<String, BTreeMap<String, String>>;

/// Parse an AWS INI file into its sections. Section names have their inner
/// whitespace collapsed (`[profile   dev]` is `profile dev`). A missing file
/// is `None`, not an error.
fn ini_sections(path: &Path) -> Result<Option<IniSections>, CredentialsError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(CredentialsError::Io(e)),
    };
    let mut out: IniSections = BTreeMap::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
            out.entry(name.clone()).or_default();
            current = Some(name);
            continue;
        }
        let Some(section) = current.as_ref() else {
            continue;
        };
        if let Some((k, v)) = line.split_once('=') {
            out.entry(section.clone())
                .or_default()
                .insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    Ok(Some(out))
}

/// One section of an INI file (`None` when the file or section is absent).
fn ini_section(
    path: &Path,
    name: &str,
) -> Result<Option<BTreeMap<String, String>>, CredentialsError> {
    Ok(ini_sections(path)?.and_then(|mut s| s.remove(name)))
}

/// A profile's section in the shared **config** file: `[profile name]`, or
/// for the default profile `[default]` (also `[profile default]`). A named
/// profile written `[name]` is the credentials file's spelling and is not
/// read from the config file.
fn config_profile_section(
    path: &Path,
    profile: &str,
) -> Result<Option<BTreeMap<String, String>>, CredentialsError> {
    let Some(mut sections) = ini_sections(path)? else {
        return Ok(None);
    };
    if profile == "default" {
        if let Some(s) = sections.remove("default") {
            return Ok(Some(s));
        }
    }
    Ok(sections.remove(&format!("profile {profile}")))
}

// ---------------------------------------------------------------------------
// IMDSv2
// ---------------------------------------------------------------------------

/// The IMDS credentials document.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ImdsCredentials {
    #[serde(default)]
    code: Option<String>,
    access_key_id: String,
    secret_access_key: String,
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    expiration: Option<String>,
}

/// The IMDSv2 source.
pub fn resolve_imds(
    env: &AwsEnvironment,
) -> Result<(AwsCredentials, AwsCredentialOrigin), CredentialsError> {
    if env.imds_disabled {
        return Err(not_configured(
            CredentialSource::InstanceMetadata,
            "AWS_EC2_METADATA_DISABLED is true",
        ));
    }
    let endpoint = env.imds_endpoint.clone().unwrap_or_else(|| DEFAULT_IMDS_ENDPOINT.to_string());
    let endpoint = endpoint.trim_end_matches('/').to_string();
    let env_region = env.region.clone();
    // The blocking client runs on its own thread: this is reached from
    // inside async runtimes too, where building or dropping a blocking
    // client panics.
    let handle = std::thread::spawn(move || imds_fetch(&endpoint, env_region.is_none()));
    let (doc, placement_region) = handle.join().map_err(|_| {
        not_configured(CredentialSource::InstanceMetadata, "IMDS thread panicked")
    })??;
    if let Some(code) = doc.code.as_deref().filter(|c| *c != "Success") {
        return Err(CredentialsError::Parse(format!(
            "IMDS credentials document reports Code `{code}`"
        )));
    }
    let expiration = match doc.expiration.as_deref() {
        Some(raw) => Some(
            DateTime::parse_from_rfc3339(raw)
                .map_err(|_| {
                    CredentialsError::Parse(format!("IMDS Expiration `{raw}` is not RFC 3339"))
                })?
                .with_timezone(&Utc),
        ),
        None => None,
    };
    Ok((
        AwsCredentials {
            access_key_id: doc.access_key_id,
            secret_access_key: doc.secret_access_key,
            session_token: doc.token.filter(|t| !t.is_empty()),
            region: env
                .region
                .clone()
                .or(placement_region)
                .unwrap_or_else(|| DEFAULT_REGION.to_string()),
            expiration,
        },
        AwsCredentialOrigin::InstanceMetadata,
    ))
}

/// The IMDSv2 token + GET flow. Returns the credentials document and, when
/// asked, the instance's placement region.
fn imds_fetch(
    endpoint: &str,
    want_region: bool,
) -> Result<(ImdsCredentials, Option<String>), CredentialsError> {
    let unreachable = |e: reqwest::Error| {
        not_configured(
            CredentialSource::InstanceMetadata,
            format!("IMDS at {endpoint} unreachable: {e}"),
        )
    };
    let client = reqwest::blocking::Client::builder()
        .timeout(IMDS_TIMEOUT)
        .connect_timeout(IMDS_TIMEOUT)
        .no_proxy()
        .build()
        .map_err(|e| not_configured(CredentialSource::InstanceMetadata, e.to_string()))?;
    // 1. Session token (IMDSv2).
    let resp = client
        .put(format!("{endpoint}/latest/api/token"))
        .header("X-aws-ec2-metadata-token-ttl-seconds", "21600")
        .send()
        .map_err(unreachable)?;
    if !resp.status().is_success() {
        return Err(not_configured(
            CredentialSource::InstanceMetadata,
            format!("IMDS token request returned HTTP {}", resp.status()),
        ));
    }
    let token = resp.text().map_err(unreachable)?.trim().to_string();
    if token.is_empty() {
        return Err(CredentialsError::Parse(
            "IMDS returned an empty session token".into(),
        ));
    }
    let get = |path: &str| -> Result<String, CredentialsError> {
        let resp = client
            .get(format!("{endpoint}{path}"))
            .header("X-aws-ec2-metadata-token", &token)
            .send()
            .map_err(unreachable)?;
        let status = resp.status();
        let body = resp.text().map_err(unreachable)?;
        if !status.is_success() {
            return Err(not_configured(
                CredentialSource::InstanceMetadata,
                format!("IMDS GET {path} returned HTTP {status}"),
            ));
        }
        Ok(body)
    };
    // 2. The role attached to the instance profile.
    let roles = get("/latest/meta-data/iam/security-credentials/")?;
    let role = roles
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .ok_or_else(|| {
            not_configured(
                CredentialSource::InstanceMetadata,
                "the instance has no IAM role attached",
            )
        })?
        .to_string();
    // 3. That role's temporary credentials.
    let body = get(&format!(
        "/latest/meta-data/iam/security-credentials/{role}"
    ))?;
    let doc: ImdsCredentials = serde_json::from_str(&body)
        .map_err(|e| CredentialsError::Parse(format!("IMDS credentials document: {e}")))?;
    let region = if want_region {
        get("/latest/meta-data/placement/region")
            .ok()
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty())
    } else {
        None
    };
    Ok((doc, region))
}

// ---------------------------------------------------------------------------
// ECS task role (container credentials)
// ---------------------------------------------------------------------------

/// The host the relative container-credentials URI is served from, fixed by
/// ECS (<https://docs.aws.amazon.com/sdkref/latest/guide/feature-container-credentials.html>).
const CONTAINER_ENDPOINT: &str = "http://169.254.170.2";

/// Whether this process has a container credentials endpoint configured.
pub fn container_credentials_configured(env: &AwsEnvironment) -> bool {
    env.container_relative_uri.is_some() || env.container_full_uri.is_some()
}

/// The container credentials source (an ECS task role, or any workload whose
/// platform sets `AWS_CONTAINER_CREDENTIALS_*`): one GET of the configured
/// URI, answering the same JSON document as the IMDS role credentials.
pub fn resolve_container(
    env: &AwsEnvironment,
) -> Result<(AwsCredentials, AwsCredentialOrigin), CredentialsError> {
    let url = match (&env.container_relative_uri, &env.container_full_uri) {
        (Some(relative), _) => format!("{CONTAINER_ENDPOINT}{relative}"),
        (None, Some(full)) => full.clone(),
        (None, None) => {
            return Err(not_configured(
                CredentialSource::InstanceMetadata,
                "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI and _FULL_URI are not set",
            ));
        }
    };
    let auth = env.container_auth_token.clone();
    let env_region = env.region.clone();
    // As for IMDS: a blocking client on its own thread, because this is
    // reached from inside async runtimes too.
    let fetch_url = url.clone();
    let handle = std::thread::spawn(move || -> Result<ImdsCredentials, CredentialsError> {
        let unreachable = |e: reqwest::Error| {
            not_configured(
                CredentialSource::InstanceMetadata,
                format!("container credentials endpoint {fetch_url} unreachable: {e}"),
            )
        };
        let client = reqwest::blocking::Client::builder()
            .timeout(IMDS_TIMEOUT)
            .connect_timeout(IMDS_TIMEOUT)
            .no_proxy()
            .build()
            .map_err(|e| not_configured(CredentialSource::InstanceMetadata, e.to_string()))?;
        let mut req = client.get(&fetch_url);
        if let Some(token) = auth {
            req = req.header(reqwest::header::AUTHORIZATION, token);
        }
        let resp = req.send().map_err(unreachable)?;
        let status = resp.status();
        let body = resp.text().map_err(unreachable)?;
        if !status.is_success() {
            return Err(not_configured(
                CredentialSource::InstanceMetadata,
                format!("container credentials endpoint returned HTTP {status}"),
            ));
        }
        serde_json::from_str(&body)
            .map_err(|e| CredentialsError::Parse(format!("container credentials document: {e}")))
    });
    let doc = handle.join().map_err(|_| {
        not_configured(
            CredentialSource::InstanceMetadata,
            "container credentials thread panicked",
        )
    })??;
    let expiration = match doc.expiration.as_deref() {
        Some(raw) => Some(
            DateTime::parse_from_rfc3339(raw)
                .map_err(|_| {
                    CredentialsError::Parse(format!(
                        "container credentials Expiration `{raw}` is not RFC 3339"
                    ))
                })?
                .with_timezone(&Utc),
        ),
        None => None,
    };
    Ok((
        AwsCredentials {
            access_key_id: doc.access_key_id,
            secret_access_key: doc.secret_access_key,
            session_token: doc.token.filter(|t| !t.is_empty()),
            region: env_region.unwrap_or_else(|| DEFAULT_REGION.to_string()),
            expiration,
        },
        AwsCredentialOrigin::ContainerCredentials,
    ))
}

// ---------------------------------------------------------------------------
// Lazy resolution and re-resolution before expiry
// ---------------------------------------------------------------------------

/// Whether `source` (or, for `Auto`, any source of the chain) is configured
/// here, decided **without network I/O and without running a helper**: the
/// environment variables, the shared files' profile sections, and for IMDS
/// an explicit endpoint override or local evidence that this host is an EC2
/// instance ([`AwsEnvironment::on_ec2`]). It answers "would the chain have
/// something to try", not "would it succeed"; the latter is only known when
/// the chain runs on the first request.
///
/// This is what lets the adapter be constructed cheaply (the daemon builds
/// its cloud adapters on startup) while a host with nothing configured still
/// reports AWS as not configured, as it did before IMDS was implemented.
pub fn check_configured(
    env: &AwsEnvironment,
    source: CredentialSource,
) -> Result<(), CredentialsError> {
    let chain = match source {
        CredentialSource::Auto => vec![
            CredentialSource::Env,
            CredentialSource::File,
            CredentialSource::InstanceMetadata,
        ],
        other => vec![other],
    };
    let mut details = Vec::new();
    for s in &chain {
        let r = match s {
            CredentialSource::Env => {
                if env.access_key_id.is_some() && env.secret_access_key.is_some() {
                    Ok(())
                } else {
                    Err("AWS_ACCESS_KEY_ID / AWS_SECRET_ACCESS_KEY not set".to_string())
                }
            }
            CredentialSource::File => profile_configured(env),
            CredentialSource::InstanceMetadata => {
                if env.imds_disabled {
                    Err("AWS_EC2_METADATA_DISABLED is true".to_string())
                } else if env.imds_endpoint.is_some() || env.on_ec2 {
                    Ok(())
                } else {
                    Err(
                        "no AWS_EC2_METADATA_SERVICE_ENDPOINT and this host is not an EC2 instance"
                            .to_string(),
                    )
                }
            }
            CredentialSource::Auto => continue,
        };
        match r {
            Ok(()) => return Ok(()),
            Err(detail) => details.push(detail),
        }
    }
    if chain.len() == 1 {
        return Err(not_configured(chain[0], details.join("; ")));
    }
    Err(CredentialsError::Missing {
        cloud: CLOUD_ID,
        tried: chain,
    })
}

/// Whether the profile in effect names credentials (static keys, a
/// `credential_process` or an AWS CLI login) in the shared files. Reads the
/// files only.
pub(crate) fn profile_configured(env: &AwsEnvironment) -> Result<(), String> {
    let profile = env.profile_name().to_string();
    let creds_section = env
        .credentials_path()
        .and_then(|p| ini_section(&p, &profile).ok().flatten())
        .unwrap_or_default();
    let config_section = env
        .config_path()
        .and_then(|p| config_profile_section(&p, &profile).ok().flatten())
        .unwrap_or_default();
    let names_credentials = |s: &BTreeMap<String, String>| {
        (s.contains_key("aws_access_key_id") && s.contains_key("aws_secret_access_key"))
            || s.contains_key("credential_process")
    };
    let login = ["sso_session", "sso_start_url", "login_session"]
        .iter()
        .any(|k| config_section.contains_key(*k));
    if names_credentials(&creds_section) || names_credentials(&config_section) || login {
        Ok(())
    } else {
        Err(format!(
            "profile `{profile}` names no credentials in the shared files"
        ))
    }
}

/// Local evidence that this host is an EC2 instance, read from files only
/// (never the network): the DMI system or board vendor `Amazon EC2` (Nitro
/// instances) or a Xen hypervisor UUID starting with `ec2` (older Xen
/// instances), the checks AWS documents for identifying an instance
/// (<https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/identify_ec2_instances.html>).
/// Other platforms report `false`; there the instance-role source is used
/// when `AWS_EC2_METADATA_SERVICE_ENDPOINT` names the endpoint.
pub fn detect_ec2_host() -> bool {
    #[cfg(target_os = "linux")]
    {
        let read =
            |p: &str| std::fs::read_to_string(p).map(|s| s.trim().to_string()).unwrap_or_default();
        let vendor_is_ec2 = |p: &str| read(p).eq_ignore_ascii_case("Amazon EC2");
        vendor_is_ec2("/sys/devices/virtual/dmi/id/sys_vendor")
            || vendor_is_ec2("/sys/devices/virtual/dmi/id/board_vendor")
            || read("/sys/hypervisor/uuid").to_ascii_lowercase().starts_with("ec2")
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// How a provider obtains credentials.
enum Refresh {
    /// Fixed credentials (handed in by the caller); never re-resolved.
    Fixed,
    /// Resolve from this environment and source: first on the first request,
    /// then again whenever the credentials near their expiry.
    Chain {
        env: Box<AwsEnvironment>,
        source: CredentialSource,
    },
    /// Mint a fresh STS session ([`crate::aws_session::SessionMinter`]) on
    /// the first request and whenever the current one nears its expiry. The
    /// minter holds any long-lived material, so it never lives in the
    /// provider.
    Mint(std::sync::Arc<dyn Fn() -> Result<AwsCredentials, CredentialsError> + Send + Sync>),
}

/// Holds the adapter's credentials. A chain-backed provider resolves them
/// **lazily**, on the first request that needs them (constructing it does no
/// network I/O and runs no helper, so building the adapter cannot hold up
/// the daemon's startup), and resolves them again shortly before they
/// expire, so a long-running daemon keeps working past the lifetime of the
/// temporary credentials it first obtained.
pub struct AwsCredentialProvider {
    current: Mutex<Option<AwsCredentials>>,
    refresh: Refresh,
    margin: Duration,
}

impl std::fmt::Debug for AwsCredentialProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AwsCredentialProvider").field("margin", &self.margin).finish()
    }
}

impl AwsCredentialProvider {
    /// A provider over fixed credentials (they are never re-resolved).
    pub fn fixed(creds: AwsCredentials) -> Self {
        Self {
            current: Mutex::new(Some(creds)),
            refresh: Refresh::Fixed,
            margin: DEFAULT_REFRESH_MARGIN,
        }
    }

    /// A provider that resolves from `env` and `source` on the first request,
    /// and again whenever the credentials come within `margin` of their
    /// expiry. Fails only when no source is configured at all
    /// ([`check_configured`]); nothing is resolved here.
    pub fn lazy(
        env: AwsEnvironment,
        source: CredentialSource,
        margin: Duration,
    ) -> Result<Self, CredentialsError> {
        check_configured(&env, source)?;
        Ok(Self {
            current: Mutex::new(None),
            refresh: Refresh::Chain {
                env: Box::new(env),
                source,
            },
            margin,
        })
    }

    /// A provider that mints a session with `mint` on the first request and
    /// again within `margin` of the session's expiry. Nothing is minted here.
    pub fn minted(
        mint: std::sync::Arc<dyn Fn() -> Result<AwsCredentials, CredentialsError> + Send + Sync>,
        margin: Duration,
    ) -> Self {
        Self {
            current: Mutex::new(None),
            refresh: Refresh::Mint(mint),
            margin,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<AwsCredentials>> {
        self.current.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The credentials to sign the next request with: the current ones, or
    /// freshly resolved ones when there are none yet or the current ones
    /// expire within the margin. A failed re-resolution keeps the current
    /// credentials while they are still valid and is an error once they have
    /// expired. The lock is held while resolving, so concurrent requests
    /// share one resolution instead of each running the chain.
    pub fn current(&self) -> Result<AwsCredentials, CredentialsError> {
        let mut guard = self.lock();
        if matches!(self.refresh, Refresh::Fixed) {
            return guard.clone().ok_or_else(|| {
                not_configured(CredentialSource::Auto, "the fixed credentials are missing")
            });
        }
        let now = Utc::now();
        let margin = chrono::Duration::from_std(self.margin).unwrap_or(chrono::Duration::zero());
        let still_valid_until = match guard.as_ref() {
            None => None,
            Some(creds) => match creds.expiration {
                // Long-lived keys are never re-resolved.
                None => return Ok(creds.clone()),
                Some(expiration) if expiration - margin > now => return Ok(creds.clone()),
                Some(expiration) => Some(expiration),
            },
        };
        let resolved = match &self.refresh {
            Refresh::Chain { env, source } => resolve(env, *source),
            Refresh::Mint(mint) => mint().map(|c| (c, AwsCredentialOrigin::MintedSession)),
            // Returned above; kept as an error so the match stays exhaustive
            // without a panic path.
            Refresh::Fixed => {
                return Err(not_configured(
                    CredentialSource::Auto,
                    "fixed credentials never refresh",
                ));
            }
        };
        match resolved {
            Ok((mut fresh, origin)) => {
                // The region stays the one the first resolution settled on.
                if let Some(previous) = guard.as_ref() {
                    fresh.region = previous.region.clone();
                }
                tracing::info!(
                    ?origin,
                    region = %fresh.region,
                    expires = ?fresh.expiration,
                    first = still_valid_until.is_none(),
                    "resolved AWS credentials"
                );
                *guard = Some(fresh.clone());
                Ok(fresh)
            }
            Err(err) => match (guard.as_ref(), still_valid_until) {
                (Some(creds), Some(expiration)) if expiration > now => {
                    tracing::warn!(error = %err, "re-resolving AWS credentials failed; the current ones are still valid");
                    Ok(creds.clone())
                }
                _ => Err(err),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_command_line_handles_quotes() {
        assert_eq!(
            split_command_line(r#"/usr/bin/helper --profile "my dev" 'a b' c\ d"#).unwrap(),
            vec!["/usr/bin/helper", "--profile", "my dev", "a b", "c d"]
        );
        assert!(split_command_line("'open").is_err());
        assert_eq!(split_command_line("   ").unwrap(), Vec::<String>::new());
    }

    #[test]
    fn config_profile_section_reads_profile_prefix_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config");
        std::fs::write(
            &path,
            "[default]\nregion = eu-west-1\n[foo]\nregion = ap-south-1\n[profile   bar]\nregion = sa-east-1\n",
        )
        .unwrap();
        let default = config_profile_section(&path, "default").unwrap().unwrap();
        assert_eq!(default.get("region").map(String::as_str), Some("eu-west-1"));
        assert!(config_profile_section(&path, "foo").unwrap().is_none());
        let bar = config_profile_section(&path, "bar").unwrap().unwrap();
        assert_eq!(bar.get("region").map(String::as_str), Some("sa-east-1"));
    }

    #[test]
    fn missing_files_are_not_errors() {
        let dir = tempfile::tempdir().unwrap();
        let env = AwsEnvironment {
            home: Some(dir.path().to_path_buf()),
            ..AwsEnvironment::default()
        };
        assert!(matches!(
            resolve_profile(&env),
            Err(CredentialsError::SourceNotConfigured { .. })
        ));
    }

    #[test]
    fn debug_redacts_secrets() {
        let creds = AwsCredentials {
            access_key_id: "AKIA".into(),
            secret_access_key: "super-secret".into(),
            session_token: Some("tok-secret".into()),
            region: "us-east-1".into(),
            expiration: None,
        };
        let shown = format!("{creds:?}");
        assert!(!shown.contains("super-secret") && !shown.contains("tok-secret"));
    }
}
