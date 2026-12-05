// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore bootcmd AAAAIK clientkeyclientkeyclientkey hostkeyhostkeyhostkeyhost EAAAAA

//! The contract world of the AWP2 launch tests: the recording STS and EC2
//! endpoints, a real vault holding the `aws-provisioner` credential, the
//! shared adapter built on it as the daemon builds it, and readers of what
//! a launch sent (its tags, its user data and the dead-man in it).
//!
//! Not part of `support/mod.rs`: that module is also compiled, through
//! `#[path]`, by test binaries of crates that do not depend on `ah-vault`
//! (`ah-reprobuild-cache`'s `nsp10_plain_ami_bundle_fallback`), so the tests
//! that use this world declare it themselves, next to `mod support;`.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use ah_cloud_vm::aws::{
    AwsCredentials, AwsEc2Config, AwsEc2Orchestrator, AwsEnvironment, AwsLaunchOptions,
};
use ah_cloud_vm::aws_launch_contract::{AwsNetwork, DEAD_MAN_DEADLINE_FILE};
use ah_cloud_vm::aws_plain_base::PlainBaseAccess;
use ah_cloud_vm::aws_provisioner::{
    AwsProvisionerCredential, ProvisionerMaterial, ProvisionerMetadata, Secret,
    VaultProvisionerStore,
};
use ah_cloud_vm::aws_session::{
    AwsCredentialConfig, AwsCredentialSource, AwsSessionContext, CredentialSelection,
};
use ah_cloud_vm::aws_tags::AwsLimits;
use ah_vault::Vault;
use ah_vm::VmCreateOptions;
use chrono::{DateTime, Utc};

use crate::support::aws_fakes::{Ec2Fake, KeyRecord, StsFake, event_log, key_store};
use crate::support::{action_of, requests_for};

pub const ACCOUNT: &str = "123456789012";
pub const PROVISIONER_ROLE: &str = "arn:aws:iam::123456789012:role/ah-provisioner";
pub const VAULT_PASSPHRASE: &str = "awp2-launch-vault-passphrase";
pub const STATIC_KEY_ID: &str = "AKIAAWP2LAUNCH000001";
pub const STATIC_SECRET: &str = "awp2LaunchStaticSecretKeyValue0123456789";
pub const SESSION_ID: &str = "sess-awp2-launch";
pub const INGRESS: &str = "203.0.113.4/32";
pub const INGRESS_V6: &str = "2001:db8::/48";

pub const CLIENT_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIK0nsp10clientkeyclientkeyclientkeyAA awp2";
pub const HOST_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIK0nsp10hostkeyhostkeyhostkeyhostAA host";
pub const HOST_PRIVATE: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA-awp2-host\n-----END OPENSSH PRIVATE KEY-----\n";

/// Every EC2 action that creates a resource.
pub const CREATE_ACTIONS: &[&str] = &[
    "RunInstances",
    "CreateVolume",
    "CreateNetworkInterface",
    "CreateSecurityGroup",
    "CreateKeyPair",
    "ImportKeyPair",
    "CreateSnapshot",
    "CreateSnapshots",
    "CreateImage",
    "CopyImage",
    "AllocateAddress",
];

pub struct World {
    pub sts: StsFake,
    pub ec2: Ec2Fake,
    _vault_dir: tempfile::TempDir,
    /// The run ledgers' directory, so no launch writes to the user's state.
    pub ledger_dir: tempfile::TempDir,
    store: Arc<VaultProvisionerStore>,
}

impl World {
    pub fn new() -> Self {
        let keys = key_store();
        let events = event_log();
        keys.lock().unwrap().insert(
            STATIC_KEY_ID.to_string(),
            KeyRecord {
                secret: STATIC_SECRET.to_string(),
                token: None,
                arn: format!("arn:aws:iam::{ACCOUNT}:user/ah-provisioner-key"),
            },
        );
        let sts = StsFake::start(keys.clone(), events.clone(), ACCOUNT);
        sts.allow_role(PROVISIONER_ROLE);
        let ec2 = Ec2Fake::start(keys, events);
        let vault_dir = tempfile::tempdir().unwrap();
        let store = vault_store_with(vault_dir.path());
        Self {
            sts,
            ec2,
            _vault_dir: vault_dir,
            ledger_dir: tempfile::tempdir().unwrap(),
            store,
        }
    }

    /// The daemon's shared adapter on the contract's default source, in
    /// `region`, with `limits`, `network` and the configured `launch`.
    pub fn shared(
        &self,
        region: &str,
        limits: AwsLimits,
        network: AwsNetwork,
        launch: AwsLaunchOptions,
    ) -> AwsEc2Orchestrator {
        AwsEc2Orchestrator::from_session_credentials(
            AwsEnvironment {
                endpoint_sts: Some(self.sts.url().to_string()),
                region: Some(region.to_string()),
                ..AwsEnvironment::default()
            },
            AwsEc2Config {
                endpoint_override: Some(self.ec2.url().to_string()),
                credential: AwsCredentialConfig {
                    selection: CredentialSelection::Session(AwsCredentialSource::VaultStaticKey),
                    role_arn: Some(PROVISIONER_ROLE.to_string()),
                    region: Some(region.to_string()),
                    rotate_after_days: 0,
                    ..AwsCredentialConfig::default()
                },
                limits,
                network,
                launch,
                ledger_dir: Some(self.ledger_dir.path().to_path_buf()),
                ..AwsEc2Config::default()
            },
            Some(self.store.clone()),
        )
        .expect("the shared adapter")
    }

    /// The legacy chain: fixed credentials, no session, none of the contract.
    pub fn legacy(&self, network: AwsNetwork) -> AwsEc2Orchestrator {
        AwsEc2Orchestrator::new(
            AwsCredentials {
                access_key_id: STATIC_KEY_ID.to_string(),
                secret_access_key: STATIC_SECRET.to_string(),
                session_token: None,
                region: "eu-west-1".to_string(),
                expiration: None,
            },
            AwsEc2Config {
                endpoint_override: Some(self.ec2.url().to_string()),
                network,
                ..AwsEc2Config::default()
            },
        )
        .expect("the legacy adapter")
    }

    pub fn create_calls(&self) -> usize {
        self.ec2
            .requests()
            .iter()
            .filter(|r| CREATE_ACTIONS.contains(&action_of(r).as_str()))
            .count()
    }

    /// The `RunInstances` requests from the `from`-th request on.
    pub fn run_instances_since(&self, from: usize) -> Vec<BTreeMap<String, String>> {
        requests_for(&self.ec2.requests()[from..], "RunInstances")
    }
}

pub fn vault_store_with(dir: &Path) -> Arc<VaultProvisionerStore> {
    let mut vault = Vault::open(dir);
    vault.create(VAULT_PASSPHRASE).expect("create the vault");
    let store = Arc::new(VaultProvisionerStore::new(vault));
    store
        .put(&AwsProvisionerCredential {
            name: "aws-provisioner".into(),
            metadata: ProvisionerMetadata {
                account_id: ACCOUNT.into(),
                role_arn: PROVISIONER_ROLE.into(),
                region: "us-east-1".into(),
                key_id: STATIC_KEY_ID.into(),
                created_at: Utc::now(),
                rotated_at: None,
            },
            material: ProvisionerMaterial::StaticKey {
                access_key_id: STATIC_KEY_ID.into(),
                secret_access_key: Secret::new(STATIC_SECRET),
            },
        })
        .expect("seal the credential");
    store
}

pub fn ingress() -> AwsNetwork {
    AwsNetwork {
        ingress: vec![INGRESS.to_string(), INGRESS_V6.to_string()],
    }
}

pub fn bootstrap() -> ah_cloud_bootstrap::BootstrapPayload {
    use ah_cloud_bootstrap::{
        BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod,
    };
    BootstrapPayload::new(
        "ah-awp2-launch-vm".to_string(),
        "org-awp2",
        "project-awp2",
        CreatorCredential {
            ssh_authorized_key: String::new(),
            ssh_from_cidrs: vec![],
            ssh_user: "admin".to_string(),
            purpose: "awp2-launch".to_string(),
        },
        EnrollmentDetails {
            server_url: "https://ah.example.test".to_string(),
            fleet_url: None,
            server_spiffe_id: "spiffe://example.test/ah/serve".to_string(),
            server_tls_pin_sha256: "a".repeat(64),
            method: EnrollmentMethod::JwtToken,
            token: Some("bootstrap.jwt.token".to_string()),
            token_jti: Some("jti-awp2-launch".to_string()),
            token_expires_at: None,
            iid_attestor: None,
            feature_set_hint: vec![],
        },
    )
}

pub fn access() -> PlainBaseAccess {
    PlainBaseAccess {
        authorized_key: CLIENT_KEY.to_string(),
        host_private_key: HOST_PRIVATE.to_string(),
        host_public_key: HOST_KEY.to_string(),
    }
}

pub fn opts() -> VmCreateOptions<'static> {
    VmCreateOptions {
        name: Some("ah-awp2-launch"),
        image: "ami-0awp2base",
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        mounts: Vec::new(),
        ssh_user: None,
        cloud_init: None,
    }
}

pub fn context(lease: &str) -> AwsSessionContext {
    AwsSessionContext::for_launch(lease, Some(SESSION_ID)).expect("a valid launch context")
}

pub fn deadline_tag(deadline: DateTime<Utc>) -> String {
    deadline.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// The tags of `TagSpecification.N` for `kind` in a create request.
pub fn spec_tags(form: &BTreeMap<String, String>, kind: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for spec in 1.. {
        let Some(k) = form.get(&format!("TagSpecification.{spec}.ResourceType")) else {
            break;
        };
        if k != kind {
            continue;
        }
        for n in 1.. {
            let Some(key) = form.get(&format!("TagSpecification.{spec}.Tag.{n}.Key")) else {
                break;
            };
            out.insert(
                key.clone(),
                form.get(&format!("TagSpecification.{spec}.Tag.{n}.Value"))
                    .cloned()
                    .unwrap_or_default(),
            );
        }
    }
    out
}

/// The decoded `UserData` of a `RunInstances`.
pub fn user_data(form: &BTreeMap<String, String>) -> String {
    let bytes = ah_cloud_bootstrap::base64_decode(form.get("UserData").expect("UserData"))
        .expect("base64 UserData");
    String::from_utf8(bytes).expect("UTF-8 UserData")
}

/// The `#cloud-config` documents of a user data (itself, or the
/// `text/cloud-config` parts of a MIME multi-part document), without their
/// marker line.
pub fn cloud_configs(text: &str) -> Vec<String> {
    if let Some(rest) = text.strip_prefix("Content-Type: multipart/mixed; boundary=\"") {
        let boundary = &rest[..rest.find('"').expect("boundary")];
        return text
            .split(&format!("--{boundary}"))
            .filter_map(|part| {
                let (head, body) = part.split_once("\r\n\r\n")?;
                head.contains("text/cloud-config").then(|| {
                    body.trim_end_matches("\r\n")
                        .strip_prefix("#cloud-config\n")
                        .expect("the part is a cloud-config")
                        .to_string()
                })
            })
            .collect();
    }
    text.strip_prefix("#cloud-config\n").map(str::to_string).into_iter().collect()
}

/// The deadlines the dead-man entries of a user data's `bootcmd`s schedule
/// (the literal they write to the deadline file).
pub fn scheduled_deadlines(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for doc in cloud_configs(text) {
        let parsed: serde_yaml::Value = serde_yaml::from_str(&doc).expect("YAML (or JSON)");
        for entry in parsed["bootcmd"].as_sequence().cloned().unwrap_or_default() {
            let script = entry[2].as_str().unwrap_or_default().to_string();
            if !script.contains(DEAD_MAN_DEADLINE_FILE) {
                continue;
            }
            let marker = "printf '%s\\n' '";
            let start = script.find(marker).expect("the script writes its deadline") + marker.len();
            out.push(script[start..start + 20].to_string());
        }
    }
    out
}
