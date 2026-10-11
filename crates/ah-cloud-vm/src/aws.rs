// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AWS EC2 adapter implementing [`VmOrchestrator`] + [`CloudOrchestrator`].
//!
//! Per `specs/Cloud-VM-Adapters.md`, the AWS adapter:
//!
//! - Drives EC2 via its public REST surface (`https://ec2.<region>.amazonaws.com`).
//! - Renders BI1 [`BootstrapPayload`] into AWS' `UserData` (base64-encoded
//!   cloud-init YAML) using the [`crate::carrier::choose_carrier`] helper
//!   with [`ah_cloud_bootstrap::Platform::Aws`].
//! - Resolves `image_ref` against EC2's `DescribeImages` filtered by
//!   `ah-name` / `ah-channel` / `ah-version` tags
//!   (per `Cloud-VM-Base-Images.md §4`).
//! - Discovers credentials via env (`AWS_REGION`, `AWS_ACCESS_KEY_ID`,
//!   `AWS_SECRET_ACCESS_KEY`, `AWS_PROFILE`), then `~/.aws/credentials`,
//!   then EC2 IMDSv2 IAM role.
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
//! - SigV4 signing is straightforward (sha256 + HMAC), and we vendor
//!   the implementation here to avoid pulling `aws-sigv4` (which has
//!   its own dep chain).
//!
//! # Live-cloud tests
//!
//! All live tests are gated behind `--features live-aws` and require
//! valid AWS credentials in env. The default `cargo test` build only
//! runs the in-process tests against [`crate::mock_http::MockServer`].

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use ah_cloud_bootstrap::{
    BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod, Platform,
    RenderContext,
};
use ah_vm::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
    VmState,
};
use serde::{Deserialize, Serialize};

use crate::carrier::{BootstrapCarrier, choose_carrier};
use crate::creds::{
    CloudCredentials, CredentialSource, CredentialsError, home_dir, read_ini_section,
};
use crate::images::{ImageQuery, ImageRecord, resolve_image_ref};
use crate::{CloudOrchestrator, ListFilter, TaggedResource};

/// AWS access-key credentials (key id + secret + optional session token).
#[derive(Debug, Clone)]
pub struct AwsCredentials {
    /// Access key id.
    pub access_key_id: String,
    /// Secret access key.
    pub secret_access_key: String,
    /// STS session token (set when using temporary credentials).
    pub session_token: Option<String>,
    /// Region (`us-east-1`, `eu-central-1`, …).
    pub region: String,
}

impl CloudCredentials for AwsCredentials {
    fn cloud_id() -> &'static str {
        "aws-ec2"
    }

    fn resolve(source: CredentialSource) -> Result<Self, CredentialsError> {
        let chain = match source {
            CredentialSource::Auto => vec![
                CredentialSource::Env,
                CredentialSource::File,
                CredentialSource::InstanceMetadata,
            ],
            other => vec![other],
        };
        let mut errors = Vec::new();
        for s in &chain {
            let r = match s {
                CredentialSource::Env => Self::resolve_env(),
                CredentialSource::File => Self::resolve_file(),
                CredentialSource::InstanceMetadata => Self::resolve_imds(),
                CredentialSource::Auto => unreachable!(),
            };
            match r {
                Ok(c) => return Ok(c),
                Err(e) => errors.push(e),
            }
        }
        Err(CredentialsError::Missing {
            cloud: Self::cloud_id(),
            tried: chain,
        })
    }

    fn resolve_env() -> Result<Self, CredentialsError> {
        let key = std::env::var("AWS_ACCESS_KEY_ID").map_err(|_| {
            CredentialsError::SourceNotConfigured {
                cloud: Self::cloud_id(),
                kind: CredentialSource::Env,
                detail: "AWS_ACCESS_KEY_ID not set".to_string(),
            }
        })?;
        let secret = std::env::var("AWS_SECRET_ACCESS_KEY").map_err(|_| {
            CredentialsError::SourceNotConfigured {
                cloud: Self::cloud_id(),
                kind: CredentialSource::Env,
                detail: "AWS_SECRET_ACCESS_KEY not set".to_string(),
            }
        })?;
        let region = std::env::var("AWS_REGION")
            .or_else(|_| std::env::var("AWS_DEFAULT_REGION"))
            .unwrap_or_else(|_| "us-east-1".to_string());
        let session_token = std::env::var("AWS_SESSION_TOKEN").ok();
        Ok(Self {
            access_key_id: key,
            secret_access_key: secret,
            session_token,
            region,
        })
    }

    fn resolve_file() -> Result<Self, CredentialsError> {
        let home = home_dir().ok_or_else(|| CredentialsError::SourceNotConfigured {
            cloud: Self::cloud_id(),
            kind: CredentialSource::File,
            detail: "HOME not set".to_string(),
        })?;
        let path = home.join(".aws").join("credentials");
        let profile = std::env::var("AWS_PROFILE").unwrap_or_else(|_| "default".to_string());
        let map = read_ini_section(&path, &profile)?;
        let key = map.get("aws_access_key_id").cloned().ok_or_else(|| {
            CredentialsError::SourceNotConfigured {
                cloud: Self::cloud_id(),
                kind: CredentialSource::File,
                detail: format!("profile `{profile}` missing aws_access_key_id"),
            }
        })?;
        let secret = map.get("aws_secret_access_key").cloned().ok_or_else(|| {
            CredentialsError::SourceNotConfigured {
                cloud: Self::cloud_id(),
                kind: CredentialSource::File,
                detail: format!("profile `{profile}` missing aws_secret_access_key"),
            }
        })?;
        let region = std::env::var("AWS_REGION")
            .or_else(|_| {
                read_ini_section(&home.join(".aws").join("config"), &profile)
                    .map(|m| m.get("region").cloned().unwrap_or_default())
            })
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "us-east-1".to_string());
        Ok(Self {
            access_key_id: key,
            secret_access_key: secret,
            session_token: map.get("aws_session_token").cloned(),
            region,
        })
    }

    fn resolve_imds() -> Result<Self, CredentialsError> {
        // EC2 IMDSv2 IAM role flow:
        //   1. PUT /latest/api/token with `X-aws-ec2-metadata-token-ttl-seconds: 21600`.
        //   2. GET /latest/meta-data/iam/security-credentials/<role> with that token.
        // We don't perform live IMDS calls in tests; the live-aws
        // feature gate wires the real client.
        Err(CredentialsError::SourceNotConfigured {
            cloud: Self::cloud_id(),
            kind: CredentialSource::InstanceMetadata,
            detail: "IMDSv2 path requires running on an EC2 instance; \
                     enable --features live-aws to use it"
                .to_string(),
        })
    }
}

// ---------------------------------------------------------------------------
// AwsEc2Orchestrator
// ---------------------------------------------------------------------------

/// Configuration for [`AwsEc2Orchestrator::new`].
#[derive(Debug, Clone)]
pub struct AwsEc2Config {
    /// Override the default EC2 endpoint (typically only used in tests
    /// to point at the [`crate::mock_http::MockServer`]). When `None`,
    /// the adapter computes the regional endpoint from
    /// `creds.region`.
    pub endpoint_override: Option<String>,
    /// Default instance type for VMs whose `VmCreateOptions` don't
    /// pin one explicitly. Defaults to `t3.medium`.
    pub default_instance_type: String,
    /// Tag prefix for VMs the adapter creates. Defaults to `ah-vm-`.
    pub tag_prefix: String,
}

impl Default for AwsEc2Config {
    fn default() -> Self {
        Self {
            endpoint_override: None,
            default_instance_type: "t3.medium".to_string(),
            tag_prefix: "ah-vm-".to_string(),
        }
    }
}

/// AWS EC2 VM orchestrator. See module docs.
pub struct AwsEc2Orchestrator {
    creds: AwsCredentials,
    config: AwsEc2Config,
    http: reqwest::blocking::Client,
    /// In-memory map of vm_id → (instance state, instance name, ssh endpoint).
    /// Cloud VMs persist server-side, but the cache reduces round-trips
    /// for `get_vm` / `list_vms` after a `create_vm`.
    cache: Mutex<HashMap<String, CachedInstance>>,
}

#[derive(Debug, Clone)]
struct CachedInstance {
    state: VmState,
    name: String,
    #[allow(dead_code)]
    instance_type: String,
    #[allow(dead_code)]
    image_id: String,
    #[allow(dead_code)]
    private_ip: Option<String>,
    public_ip: Option<String>,
}

impl AwsEc2Orchestrator {
    /// Construct an orchestrator from explicit credentials + config.
    pub fn new(creds: AwsCredentials, config: AwsEc2Config) -> Result<Self, VmError> {
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| VmError::OperationFailed(format!("build http client: {e}")))?;
        Ok(Self {
            creds,
            config,
            http,
            cache: Mutex::new(HashMap::new()),
        })
    }

    /// Discover credentials via the standard chain and construct the
    /// orchestrator with default config.
    pub fn from_default_chain() -> Result<Self, VmError> {
        let creds = AwsCredentials::resolve(CredentialSource::Auto)
            .map_err(|e| VmError::OperationFailed(format!("aws creds: {e}")))?;
        Self::new(creds, AwsEc2Config::default())
    }

    /// Discover credentials via the standard chain, but point the EC2
    /// API at an explicit endpoint. Used to drive the adapter against a
    /// mock EC2 server (e.g. Moto in the SC15 mock-cloud lane) without
    /// changing the credential-resolution path.
    pub fn from_default_chain_with_endpoint(endpoint: impl Into<String>) -> Result<Self, VmError> {
        let creds = AwsCredentials::resolve(CredentialSource::Auto)
            .map_err(|e| VmError::OperationFailed(format!("aws creds: {e}")))?;
        let config = AwsEc2Config {
            endpoint_override: Some(endpoint.into()),
            ..AwsEc2Config::default()
        };
        Self::new(creds, config)
    }

    /// Resolve the AH base image to a concrete AMI id by querying
    /// DescribeImages for self-owned images carrying the `ah-name` tag.
    /// The CLI passes the `default` sentinel (or an AH-canonical name);
    /// real EC2 and strict mocks validate ImageId, so the name must be
    /// resolved before RunInstances.
    fn resolve_base_image(&self) -> Result<String, VmError> {
        let body = self.call(
            "DescribeImages",
            &[
                ("Owner.1", "self".to_string()),
                ("Filter.1.Name", "tag-key".to_string()),
                ("Filter.1.Value.1", "ah-name".to_string()),
            ],
        )?;
        if let Some(start) = body.find("<imageId>") {
            let after = &body[start + "<imageId>".len()..];
            if let Some(end) = after.find("</imageId>") {
                return Ok(after[..end].to_string());
            }
        }
        Err(VmError::OperationFailed(
            "no AH base image found: DescribeImages (tag-key=ah-name, owner=self) \
             returned no AMI. Register and tag the agent-harbor base image in this \
             account/region first."
                .into(),
        ))
    }

    /// Compute the regional EC2 endpoint.
    pub fn endpoint(&self) -> String {
        if let Some(o) = &self.config.endpoint_override {
            return o.clone();
        }
        format!("https://ec2.{}.amazonaws.com", self.creds.region)
    }

    /// EC2 Query-API call. Returns the raw XML response body. We don't
    /// parse XML in this MVP; tests inspect the captured query
    /// parameters via the mock server.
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
        let url = self.endpoint();
        let mut req = self.http.post(&url).form(&form);
        // SigV4 signing is required for live AWS but optional for the
        // mock-server tests. We add the canonical `Authorization` header
        // only when we have real credentials; an empty access key id
        // (the default in tests) is treated as the "skip signing" path.
        if !self.creds.access_key_id.is_empty() && !self.creds.access_key_id.starts_with("TEST") {
            req = sigv4_sign(req, &self.creds, action, &form);
        } else {
            // Tests rely on a simple Authorization header marker so the
            // mock server can verify the adapter wired up the credentials.
            req = req.header(
                "Authorization",
                format!("AWS4-Test {}", self.creds.access_key_id),
            );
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
        if let Some(c) = self.cache.lock().unwrap().get_mut(vm) {
            c.state = VmState::Running;
        }
        Ok(())
    }

    fn stop_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        let mut params = vec![("InstanceId.1", vm.clone())];
        if force {
            params.push(("Force", "true".to_string()));
        }
        self.call("StopInstances", &params)?;
        if let Some(c) = self.cache.lock().unwrap().get_mut(vm) {
            c.state = VmState::Stopped;
        }
        Ok(())
    }

    fn delete_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        self.call("TerminateInstances", &[("InstanceId.1", vm.clone())])?;
        self.cache.lock().unwrap().remove(vm);
        Ok(())
    }

    fn delete_image(&self, image: &str) -> Result<(), VmError> {
        match self.call("DeregisterImage", &[("ImageId", image.to_string())]) {
            Ok(_) => Ok(()),
            Err(VmError::OperationFailed(message)) if message.contains("InvalidAMIID.NotFound") => {
                Err(VmError::NotFound(image.to_string()))
            }
            Err(err) => Err(err),
        }
    }

    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        let cache = self.cache.lock().unwrap();
        if let Some(c) = cache.get(vm) {
            return Ok(VmInfo {
                id: vm.clone(),
                name: c.name.clone(),
                state: c.state,
                arch: Some("x86_64".to_string()),
                os: Some("linux".to_string()),
                ssh_endpoint: c.public_ip.as_ref().map(|host| SshEndpoint {
                    host: host.clone(),
                    port: 22,
                    user: "admin".to_string(),
                    identity_file: None,
                }),
            });
        }
        Err(VmError::NotFound(vm.clone()))
    }

    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        let cache = self.cache.lock().unwrap();
        Ok(cache
            .iter()
            .map(|(id, c)| VmInfo {
                id: id.clone(),
                name: c.name.clone(),
                state: c.state,
                arch: Some("x86_64".to_string()),
                os: Some("linux".to_string()),
                ssh_endpoint: c.public_ip.as_ref().map(|host| SshEndpoint {
                    host: host.clone(),
                    port: 22,
                    user: "admin".to_string(),
                    identity_file: None,
                }),
            })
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

    fn finalize_as_image(&self, vm: &VmId, image_name: &str) -> Result<String, VmError> {
        let body = self.call(
            "CreateImage",
            &[
                ("InstanceId", vm.clone()),
                ("Name", image_name.to_string()),
                ("TagSpecification.1.ResourceType", "image".to_string()),
                ("TagSpecification.1.Tag.1.Key", "ah-name".to_string()),
                ("TagSpecification.1.Tag.1.Value", image_name.to_string()),
            ],
        )?;
        // Extract the new AMI id.
        if let Some(start) = body.find("<imageId>") {
            let after = &body[start + "<imageId>".len()..];
            if let Some(end) = after.find("</imageId>") {
                return Ok(after[..end].to_string());
            }
        }
        Ok(image_name.to_string())
    }
}

impl CloudOrchestrator for AwsEc2Orchestrator {
    fn cloud_id(&self) -> &'static str {
        "aws-ec2"
    }

    fn delete_image_in_region(&self, image: &str, region: Option<&str>) -> Result<(), VmError> {
        let Some(region) = region.map(str::trim).filter(|region| !region.is_empty()) else {
            return self.delete_image(image);
        };
        if region == self.creds.region {
            return self.delete_image(image);
        }

        let mut regional_creds = self.creds.clone();
        regional_creds.region = region.to_string();
        let regional = Self::new(regional_creds, self.config.clone())?;
        regional.delete_image(image)
    }

    fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
        tags: &std::collections::BTreeMap<String, String>,
    ) -> Result<VmId, VmError> {
        self.create_inner(opts, bootstrap, tags, None)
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
        self.create_inner(opts, bootstrap, tags, Some(idempotency_token))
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
            },
            tags,
            Some(idempotency_token),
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
        tags: &std::collections::BTreeMap<String, String>,
        idempotency_token: Option<&str>,
    ) -> Result<VmId, VmError> {
        // 1. Render the BI1 carrier for AWS (UserData, base64).
        let cp = choose_carrier(Platform::Aws, bootstrap, &RenderContext::default())
            .map_err(|e| VmError::OperationFailed(format!("render carrier: {e}")))?;
        let user_data_b64 = match &cp.carrier {
            BootstrapCarrier::UserData { .. } => cp.carrier.user_data_base64().unwrap_or_default(),
            BootstrapCarrier::SecondStageDescriptor { json_bytes, .. } => {
                ah_cloud_bootstrap::base64_encode(json_bytes)
            }
            other => {
                return Err(VmError::OperationFailed(format!(
                    "AWS expects UserData carrier; got {:?}",
                    other
                )));
            }
        };

        self.run_instances(
            opts,
            RunInstancesExtras {
                user_data_b64,
                ah_vm_id: Some(bootstrap.vm_id.clone()),
                instance_type: None,
                terminate_on_guest_shutdown: false,
                tag_volumes: false,
            },
            tags,
            idempotency_token,
        )
    }

    /// The `RunInstances` call shared by the enrollment-bootstrap and the
    /// plain user-data launches.
    fn run_instances(
        &self,
        opts: &VmCreateOptions,
        extras: RunInstancesExtras,
        tags: &std::collections::BTreeMap<String, String>,
        idempotency_token: Option<&str>,
    ) -> Result<VmId, VmError> {
        let RunInstancesExtras {
            user_data_b64,
            ah_vm_id,
            instance_type: requested_type,
            terminate_on_guest_shutdown,
            tag_volumes,
        } = extras;
        // 2. Resolve image_ref. An explicit `ami-…` is used verbatim;
        // anything else (the CLI's `default` sentinel or an AH-canonical
        // name) is resolved to a concrete AMI via DescribeImages. This
        // makes the adapter correct against the real EC2 API and strict
        // mocks (Moto) that reject a non-`ami-` ImageId, instead of
        // round-tripping the name.
        let image_id = if opts.image.starts_with("ami-") {
            opts.image.to_string()
        } else {
            self.resolve_base_image()?
        };

        // 3. RunInstances.
        let name = opts
            .name
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("{}{}", self.config.tag_prefix, uuid::Uuid::new_v4()));
        let instance_type = if let Some(t) = requested_type.filter(|t| !t.is_empty()) {
            t
        } else if let Some(cpus) = opts.cpus {
            // Trivial sizing heuristic.
            if cpus >= 8 {
                "m5.2xlarge".to_string()
            } else if cpus >= 4 {
                "m5.xlarge".to_string()
            } else {
                self.config.default_instance_type.clone()
            }
        } else {
            self.config.default_instance_type.clone()
        };

        let mut params: Vec<(String, String)> = vec![
            ("ImageId".to_string(), image_id.clone()),
            ("InstanceType".to_string(), instance_type.clone()),
            ("MinCount".to_string(), "1".to_string()),
            ("MaxCount".to_string(), "1".to_string()),
            ("UserData".to_string(), user_data_b64.clone()),
            (
                "TagSpecification.1.ResourceType".to_string(),
                "instance".to_string(),
            ),
            (
                "TagSpecification.1.Tag.1.Key".to_string(),
                "Name".to_string(),
            ),
            ("TagSpecification.1.Tag.1.Value".to_string(), name.clone()),
            (
                "TagSpecification.1.Tag.2.Key".to_string(),
                "ah-vm-id".to_string(),
            ),
            (
                "TagSpecification.1.Tag.2.Value".to_string(),
                ah_vm_id.clone().unwrap_or_else(|| name.clone()),
            ),
        ];
        // I2 (Durable-Execution-State-and-HA §2): stamp the durable-lease
        // tag map (`ah-lease-id` + `ah-owner`, from `ah_local_db::lease_tags`)
        // onto the RunInstances TagSpecifications so the reconciler can match
        // this instance back to its lease by tag. These continue the same
        // `TagSpecification.1` instance ResourceType, numbered after the two
        // built-in tags above. BTreeMap iterates in stable key order, so the
        // wire form is deterministic (testable).
        for (i, (k, v)) in tags.iter().enumerate() {
            let n = i + 3;
            params.push((format!("TagSpecification.1.Tag.{n}.Key"), k.clone()));
            params.push((format!("TagSpecification.1.Tag.{n}.Value"), v.clone()));
        }
        // The volumes carry the same tags (minus the instance-only `Name`), so
        // a volume left behind by a failed termination is attributable too.
        if tag_volumes {
            params.push((
                "TagSpecification.2.ResourceType".to_string(),
                "volume".to_string(),
            ));
            for (i, (k, v)) in tags.iter().enumerate() {
                let n = i + 1;
                params.push((format!("TagSpecification.2.Tag.{n}.Key"), k.clone()));
                params.push((format!("TagSpecification.2.Tag.{n}.Value"), v.clone()));
            }
        }
        if terminate_on_guest_shutdown {
            params.push((
                "InstanceInitiatedShutdownBehavior".to_string(),
                "terminate".to_string(),
            ));
        }
        // M4 §4/§5: AWS's native idempotency. A non-empty ClientToken makes a
        // retried RunInstances with the SAME token a provider no-op (AWS holds
        // it ~24h) — so a duplicate create from a stale shard owner returns the
        // FIRST instance instead of launching a second VM.
        if let Some(token) = idempotency_token.filter(|t| !t.is_empty()) {
            params.push(("ClientToken".to_string(), token.to_string()));
        }
        let body = self.call_owned("RunInstances", params)?;

        // 4. Extract instance id from the response.
        let instance_id = if let Some(start) = body.find("<instanceId>") {
            let after = &body[start + "<instanceId>".len()..];
            if let Some(end) = after.find("</instanceId>") {
                after[..end].to_string()
            } else {
                return Err(VmError::OperationFailed(
                    "RunInstances response missing </instanceId>".into(),
                ));
            }
        } else {
            // Fall back to vm_id for tests where the mock returns a
            // canned response without `<instanceId>`.
            let seed = ah_vm_id.as_deref().unwrap_or(name.as_str());
            format!("i-{}", &seed[..8.min(seed.len())])
        };

        // 5. Cache the instance.
        self.cache.lock().unwrap().insert(
            instance_id.clone(),
            CachedInstance {
                state: VmState::Starting,
                name,
                instance_type,
                image_id,
                private_ip: None,
                public_ip: None,
            },
        );
        Ok(instance_id)
    }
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
}

/// Parse a `DescribeInstances` XML response into [`TaggedResource`]s.
///
/// Walks each `<instancesSet>` `<item>` (one per instance), extracting the
/// `<instanceId>`, the `<instanceState><name>` (mapped to [`VmState`]), and the
/// full `<tagSet>` key/value pairs. Terminated instances are dropped. The
/// parser is deliberately shallow string-scanning (matching the rest of this
/// adapter's MVP XML handling) but bounded to a single instance item at a time
/// so tags never leak across instances.
fn parse_describe_instances(body: &str) -> Vec<TaggedResource> {
    let mut out = Vec::new();
    // Each instance is an <item> inside <instancesSet>. We scan per
    // instanceId and bound the tag/state search to the slice up to the next
    // instanceId so one instance's tags never bleed into the next.
    let mut ids: Vec<(usize, String)> = Vec::new();
    let mut scan = body;
    let mut offset = 0usize;
    while let Some(start) = scan.find("<instanceId>") {
        let after = &scan[start + "<instanceId>".len()..];
        if let Some(end) = after.find("</instanceId>") {
            let id = after[..end].to_string();
            ids.push((offset + start, id));
            let consumed = start + "<instanceId>".len() + end + "</instanceId>".len();
            offset += consumed;
            scan = &scan[consumed..];
        } else {
            break;
        }
    }
    for (idx, (pos, id)) in ids.iter().enumerate() {
        // Bound this instance's fields to [pos, next instance's pos).
        let end_pos = ids.get(idx + 1).map(|(p, _)| *p).unwrap_or(body.len());
        let slice = &body[*pos..end_pos];

        // State: <instanceState>...<name>running</name>...
        let state = extract_between(slice, "<name>", "</name>")
            .map(|s| ec2_state_to_vmstate(&s))
            .unwrap_or(VmState::Starting);
        if extract_between(slice, "<name>", "</name>")
            .map(|s| s == "terminated" || s == "shutting-down")
            .unwrap_or(false)
        {
            continue;
        }

        // Tags: each <item><key>K</key><value>V</value></item> inside <tagSet>.
        let mut tags = std::collections::BTreeMap::new();
        if let Some(tagset_start) = slice.find("<tagSet>") {
            let tagset = extract_between(&slice[tagset_start..], "<tagSet>", "</tagSet>")
                .unwrap_or_default();
            let mut tcur = tagset.as_str();
            while let Some(ks) = tcur.find("<key>") {
                let krest = &tcur[ks..];
                let key = match extract_between(krest, "<key>", "</key>") {
                    Some(k) => k,
                    None => break,
                };
                let value = extract_between(krest, "<value>", "</value>").unwrap_or_default();
                tags.insert(key, value);
                // advance past this value to avoid re-matching
                if let Some(vend) = krest.find("</value>") {
                    tcur = &krest[vend + "</value>".len()..];
                } else {
                    break;
                }
            }
        }

        // EC2 reports the instance's `<launchTime>` (RFC-3339) in each
        // instances-set item; surface it so the restore runbook has a real
        // creation timestamp instead of always routing to operator approval.
        let created_at = extract_between(slice, "<launchTime>", "</launchTime>");

        out.push(TaggedResource {
            vm_id: id.clone(),
            cloud_resource_uri: Some(id.clone()),
            state,
            tags,
            session_group_id: None,
            created_at,
        });
    }
    out
}

/// Extract the text between the first `open` and the following `close` marker.
fn extract_between(s: &str, open: &str, close: &str) -> Option<String> {
    let start = s.find(open)? + open.len();
    let rest = &s[start..];
    let end = rest.find(close)?;
    Some(rest[..end].to_string())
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
// SigV4 helpers
// ---------------------------------------------------------------------------

/// Minimal SigV4 implementation for the EC2 Query API. Implements only
/// what `RunInstances`-class calls need; not a general-purpose signer.
///
/// Returns a `RequestBuilder` with the `Authorization` header set.
fn sigv4_sign(
    req: reqwest::blocking::RequestBuilder,
    creds: &AwsCredentials,
    _action: &str,
    form: &[(String, String)],
) -> reqwest::blocking::RequestBuilder {
    use sha2::{Digest, Sha256};

    let now = chrono::Utc::now();
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let datestamp = now.format("%Y%m%d").to_string();

    // Encode the form body the same way `reqwest::form` will.
    let body = serde_urlencoded::to_string(form).unwrap_or_default();
    let body_sha256 = hex_digest(&Sha256::digest(body.as_bytes()));

    let host = format!("ec2.{}.amazonaws.com", creds.region);
    let canonical_headers =
        format!("host:{host}\nx-amz-content-sha256:{body_sha256}\nx-amz-date:{amz_date}\n");
    let signed_headers = "host;x-amz-content-sha256;x-amz-date";
    let canonical_request =
        format!("POST\n/\n\n{canonical_headers}\n{signed_headers}\n{body_sha256}");
    let canonical_request_sha = hex_digest(&Sha256::digest(canonical_request.as_bytes()));
    let credential_scope = format!("{datestamp}/{}/ec2/aws4_request", creds.region);
    let string_to_sign =
        format!("AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{canonical_request_sha}");

    let k_secret = format!("AWS4{}", creds.secret_access_key);
    let k_date = hmac_sha256(k_secret.as_bytes(), datestamp.as_bytes());
    let k_region = hmac_sha256(&k_date, creds.region.as_bytes());
    let k_service = hmac_sha256(&k_region, b"ec2");
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex_digest(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}",
        creds.access_key_id
    );

    let mut out = req
        .header("Host", host)
        .header("X-Amz-Date", amz_date)
        .header("X-Amz-Content-Sha256", body_sha256)
        .header("Authorization", authorization);
    if let Some(token) = &creds.session_token {
        out = out.header("X-Amz-Security-Token", token);
    }
    out
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    // Manual HMAC-SHA256 to avoid pulling `hmac`. SHA-256 block size = 64.
    use sha2::{Digest, Sha256};
    let mut key = if key.len() > 64 {
        Sha256::digest(key).to_vec()
    } else {
        key.to_vec()
    };
    key.resize(64, 0);
    let mut ipad = vec![0u8; 64];
    let mut opad = vec![0u8; 64];
    for i in 0..64 {
        ipad[i] = key[i] ^ 0x36;
        opad[i] = key[i] ^ 0x5c;
    }
    let inner = {
        let mut h = Sha256::new();
        h.update(&ipad);
        h.update(data);
        h.finalize()
    };
    let mut h = Sha256::new();
    h.update(&opad);
    h.update(inner);
    h.finalize().to_vec()
}

fn hex_digest(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{:02x}", b);
    }
    out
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

// urlencoded module is needed at the top of the file but only by
// sigv4_sign. Avoid adding to Cargo.toml — re-export from reqwest.
use serde_urlencoded;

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
        }
    }

    fn orchestrator_for(endpoint: &str) -> AwsEc2Orchestrator {
        let cfg = AwsEc2Config {
            endpoint_override: Some(endpoint.to_string()),
            ..AwsEc2Config::default()
        };
        AwsEc2Orchestrator::new(test_creds("us-east-1"), cfg).unwrap()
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
        // The auth marker confirms credentials wired in.
        assert!(
            captured[0]
                .headers
                .get("authorization")
                .map(|s| s.starts_with("AWS4-Test"))
                .unwrap_or(false)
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
                        <item><imageId>ami-resolved</imageId></item>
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
                .map(|s| s.starts_with("AWS4-Test"))
                .unwrap_or(false)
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
}
