// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AWP1: the compatibility rule of `credential.source`, as the manager
//! decided it on 2026-11-27 (`specs/Cloud-VM-AWS-Account-Contract.md`, the
//! parameter table and "Credential details" → "Configuration"):
//!
//! 1. with no `[cloud.aws.credential]` table, the contract's default
//!    `vault-static-key` wins whenever the vault holds the `aws-provisioner`
//!    credential, even when the environment also carries AWS keys;
//! 2. a table selects its own `source` (`vault-static-key` when it names
//!    none), whatever the vault holds;
//! 3. with neither, the legacy chain runs, and the launch log names it
//!    `legacy-ambient (not contract-conformant)`.
//!
//! Each case builds the production adapter through
//! `AwsEc2Orchestrator::from_credential_config`, the constructor the
//! launcher's `aws_ec2_orchestrator` calls, with the `[cloud.aws.credential]`
//! table parsed by the production `AwsCredentialConfig::from_config_table`,
//! and drives its first EC2 call. The launch log is the adapter's `tracing`
//! output, captured on the test thread.
//!
//! Mocks (`allowed_mocks`): STS and EC2 are the recording endpoints of
//! `support::aws_fakes` (AWS has no local mode for STS, and EC2 costs money;
//! AWC-AREQ10). They verify every SigV4 signature against the keys they
//! issued, so the EC2 call's signer is proof of which credential the adapter
//! used. Everything else is real: the vault is a real `ah_vault::Vault` on a
//! temp directory (the credential is sealed into it and its presence read
//! back from its object ids), the OIDC token is a real file, and the
//! resolver, minter, signing and adapter are the production code.
//!
//! Vacuity guard: the ambient environment key is registered with the
//! endpoints, so a launch that used it would succeed: the legacy case shows
//! EC2 accepting its signature. The vault case therefore proves the vault was
//! preferred, not that the environment key was unusable.
//! Negative control: the same environment and an initialized vault that holds
//! an `aws-provisioner` credential only under another name resolve to the
//! labelled legacy chain, with no STS call at all.
//! Falsifying mutation (performed by hand, recorded in the milestone file):
//! consulting the environment before the vault in
//! `AwsEc2Orchestrator::from_credential_config` (`aws.rs`) turns the first
//! test red.

#![cfg(unix)]

mod support;

use std::path::Path;
use std::sync::{Arc, Mutex};

use ah_cloud_vm::aws::{AwsEc2Config, AwsEc2Orchestrator, AwsEnvironment};
use ah_cloud_vm::aws_provisioner::{
    AwsProvisionerCredential, ProvisionerMaterial, ProvisionerMetadata, ProvisionerStore, Secret,
    VaultProvisionerStore,
};
use ah_cloud_vm::aws_session::{
    AwsCredentialConfig, AwsCredentialSource, AwsSessionContext, LEGACY_AMBIENT_LABEL,
    ResolvedCredentialSource,
};
use ah_vault::Vault;
use ah_vm::VmOrchestrator;
use support::TestLog;
use support::aws_fakes::{Ec2Fake, EventLog, KeyRecord, KeyStore, StsFake, event_log, key_store};

const ACCOUNT: &str = "123456789012";
const PROVISIONER_ROLE: &str = "arn:aws:iam::123456789012:role/ah-provisioner";
const VAULT_PASSPHRASE: &str = "awp1-credential-source-vault-passphrase";
/// The vault's long-lived key.
const VAULT_KEY_ID: &str = "AKIAAWPSOURCEVAULT01";
const VAULT_SECRET: &str = "awp1SourceVaultStaticSecretKeyValue01234";
/// Keys in the process environment (`AWS_ACCESS_KEY_ID`), the first link of
/// the legacy chain.
const AMBIENT_KEY_ID: &str = "AKIAAWPSOURCEAMBIENT";
const AMBIENT_SECRET: &str = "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";
const LAUNCH: &str = "lease-awp1-source-launch";

struct World {
    keys: KeyStore,
    sts: StsFake,
    ec2: Ec2Fake,
    events: EventLog,
}

impl World {
    fn new() -> Self {
        let keys = key_store();
        let events = event_log();
        let sts = StsFake::start(keys.clone(), events.clone(), ACCOUNT);
        sts.allow_role(PROVISIONER_ROLE);
        let ec2 = Ec2Fake::start(keys.clone(), events.clone());
        let world = Self {
            keys,
            sts,
            ec2,
            events,
        };
        // Both long-lived keys are valid: which one signs is the adapter's
        // choice, not the endpoints'.
        world.register_key(
            VAULT_KEY_ID,
            VAULT_SECRET,
            "arn:aws:iam::123456789012:user/ah",
        );
        world.register_key(
            AMBIENT_KEY_ID,
            AMBIENT_SECRET,
            "arn:aws:iam::123456789012:user/developer",
        );
        world
    }

    fn register_key(&self, id: &str, secret: &str, arn: &str) {
        self.keys.lock().unwrap().insert(
            id.to_string(),
            KeyRecord {
                secret: secret.to_string(),
                token: None,
                arn: arn.to_string(),
            },
        );
    }

    /// A host whose environment exports AWS keys, as a developer's shell or
    /// a CI job often does.
    fn ambient_env(&self) -> AwsEnvironment {
        AwsEnvironment {
            access_key_id: Some(AMBIENT_KEY_ID.to_string()),
            secret_access_key: Some(AMBIENT_SECRET.to_string()),
            endpoint_sts: Some(self.sts.url().to_string()),
            region: Some("us-east-1".to_string()),
            imds_disabled: true,
            ..AwsEnvironment::default()
        }
    }

    /// The adapter configuration for a host whose `[cloud.aws]` has
    /// `credential_table` as its `credential` table (`Null`: no table).
    fn config(&self, credential_table: &serde_json::Value) -> AwsEc2Config {
        AwsEc2Config {
            endpoint_override: Some(self.ec2.url().to_string()),
            credential: AwsCredentialConfig::from_config_table(credential_table)
                .expect("the table parses"),
            session: Some(AwsSessionContext::new("run-awp1-source", "sess-awp1-source").unwrap()),
            ..AwsEc2Config::default()
        }
    }

    /// The EC2 calls' signers, each verified by the endpoint.
    fn ec2_signers(&self) -> Vec<String> {
        self.ec2
            .signers()
            .into_iter()
            .map(|s| s.expect("every EC2 signature verifies"))
            .collect()
    }
}

/// A real vault on `dir`, holding `credential` (when given).
fn vault_store(
    dir: &Path,
    credential: Option<&AwsProvisionerCredential>,
) -> Arc<VaultProvisionerStore> {
    let mut vault = Vault::open(dir);
    vault.create(VAULT_PASSPHRASE).expect("create the vault");
    let store = Arc::new(VaultProvisionerStore::new(vault));
    if let Some(credential) = credential {
        store.put(credential).expect("seal the credential");
    }
    store
}

/// The vault's static-key credential under `name`. Created now, so the
/// mint-time rotation (30 days by default) never runs here.
fn static_key_credential(name: &str) -> AwsProvisionerCredential {
    AwsProvisionerCredential {
        name: name.into(),
        metadata: ProvisionerMetadata {
            account_id: ACCOUNT.into(),
            role_arn: PROVISIONER_ROLE.into(),
            region: "us-east-1".into(),
            key_id: VAULT_KEY_ID.into(),
            created_at: chrono::Utc::now(),
            rotated_at: None,
        },
        material: ProvisionerMaterial::StaticKey {
            access_key_id: VAULT_KEY_ID.into(),
            secret_access_key: Secret::new(VAULT_SECRET),
        },
    }
}

/// A `tracing` writer into a shared buffer: the launch log of one case.
#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogBuffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuffer {
    type Writer = LogBuffer;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

impl LogBuffer {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

/// Build the adapter, announce one launch through it (as the operations
/// worker's `aws_adapter_for_launch` does) and send its first EC2 call, with
/// the launch log captured. Returns the adapter and the log.
fn launch(
    env: AwsEnvironment,
    config: AwsEc2Config,
    store: Option<Arc<dyn ProvisionerStore>>,
) -> (AwsEc2Orchestrator, String) {
    let log = LogBuffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .with_writer(log.clone())
        .finish();
    let orch = tracing::subscriber::with_default(subscriber, || {
        let orch = AwsEc2Orchestrator::from_credential_config(env, config, store)
            .expect("construct the adapter");
        orch.log_credential_source(Some(LAUNCH));
        // The fake answers `DescribeInstances` with no instance, which the
        // adapter may report as "not found"; only a credential failure fails.
        if let Err(e) = orch.get_vm(&"i-0awp1source".to_string()) {
            assert!(!e.to_string().contains("aws creds"), "{e}");
        }
        orch
    });
    (orch, log.text())
}

/// The launch log's line for `LAUNCH` names `label` as its credential source.
fn assert_launch_log_names(log_text: &str, label: &str, log: &TestLog) {
    log.line(format!("launch log:\n{log_text}"));
    let line = log_text
        .lines()
        .find(|l| l.contains("credential_source") && l.contains(LAUNCH))
        .unwrap_or_else(|| panic!("no credential-source line for the launch in:\n{log_text}"));
    assert!(
        line.contains(label),
        "the launch log names `{label}`: {line}"
    );
}

#[test]
fn aws_credential_source_vault_credential_wins_without_a_table() {
    let log = TestLog::new("aws_credential_source_vault_credential_wins_without_a_table");
    let work = tempfile::tempdir().unwrap();
    let world = World::new();
    let store = vault_store(
        &work.path().join("vault"),
        Some(&static_key_credential("aws-provisioner")),
    );

    let (orch, log_text) = launch(
        world.ambient_env(),
        world.config(&serde_json::Value::Null),
        Some(store),
    );

    // The contract's default, chosen because the vault holds the credential.
    assert_eq!(
        orch.credential_source(),
        Some(ResolvedCredentialSource::Session(
            AwsCredentialSource::VaultStaticKey
        ))
    );
    assert!(orch.mints_sessions());
    // One AssumeRole, signed with the vault's key, never the environment's.
    let issued = world.sts.issued();
    log.line(format!("issued: {issued:?}"));
    assert_eq!(issued.len(), 1, "one session minted");
    assert_eq!(issued[0].action, "AssumeRole");
    assert_eq!(issued[0].signer.as_deref(), Some(VAULT_KEY_ID));
    assert_eq!(
        issued[0].form.get("RoleArn").map(String::as_str),
        Some(PROVISIONER_ROLE)
    );
    assert!(issued[0].form.contains_key("Policy"), "narrowed to the run");
    // The EC2 call is signed with the minted session.
    let signers = world.ec2_signers();
    log.line(format!("ec2 signers: {signers:?}"));
    assert_eq!(signers, vec![issued[0].access_key_id.clone()]);
    assert_ne!(
        signers[0], AMBIENT_KEY_ID,
        "the environment key is not used"
    );
    // The STS exchange preceded the EC2 call, and no request to either
    // endpoint carries the environment key anywhere in its headers.
    let events = world.events.lock().unwrap().clone();
    assert_eq!(
        events.first().map(String::as_str),
        Some("sts:AssumeRole"),
        "{events:?}"
    );
    assert!(
        events[1..].iter().all(|e| e.starts_with("ec2:")),
        "{events:?}"
    );
    for req in world.sts.server.captured().iter().chain(world.ec2.requests().iter()) {
        assert!(
            !req.headers.values().any(|v| v.contains(AMBIENT_KEY_ID)),
            "the environment key reaches no endpoint: {:?}",
            req.headers
        );
    }
    assert_launch_log_names(&log_text, "vault-static-key", &log);
    assert!(!log_text.contains(LEGACY_AMBIENT_LABEL), "{log_text}");
}

#[test]
fn aws_credential_source_table_selects_its_source() {
    let log = TestLog::new("aws_credential_source_table_selects_its_source");
    let work = tempfile::tempdir().unwrap();

    // A table naming `web-identity`: used although the vault holds the
    // credential and the environment holds keys.
    {
        let world = World::new();
        let store = vault_store(
            &work.path().join("vault-web-identity"),
            Some(&static_key_credential("aws-provisioner")),
        );
        let token_file = work.path().join("oidc-token");
        std::fs::write(&token_file, "oidc-token-awp1-source\n").unwrap();
        world.sts.accept_web_identity_token("oidc-token-awp1-source");
        let table = serde_json::json!({
            "source": "web-identity",
            "role-arn": PROVISIONER_ROLE,
            "web-identity": {"token-file": token_file.to_string_lossy()},
        });
        let (orch, log_text) = launch(world.ambient_env(), world.config(&table), Some(store));
        assert_eq!(
            orch.credential_source(),
            Some(ResolvedCredentialSource::Session(
                AwsCredentialSource::WebIdentity
            ))
        );
        let issued = world.sts.issued();
        log.line(format!("web-identity issued: {issued:?}"));
        assert_eq!(issued.len(), 1);
        assert_eq!(issued[0].action, "AssumeRoleWithWebIdentity");
        assert_eq!(
            issued[0].signer, None,
            "unsigned, so no vault or environment key"
        );
        assert_eq!(world.ec2_signers(), vec![issued[0].access_key_id.clone()]);
        assert_launch_log_names(&log_text, "web-identity", &log);
        log.line("table source web-identity: ok");
    }

    // A table without `source`: the contract's default, `vault-static-key`.
    {
        let world = World::new();
        let store = vault_store(
            &work.path().join("vault-default"),
            Some(&static_key_credential("aws-provisioner")),
        );
        let table = serde_json::json!({"region": "us-east-1"});
        let (orch, log_text) = launch(world.ambient_env(), world.config(&table), Some(store));
        assert_eq!(
            orch.credential_source(),
            Some(ResolvedCredentialSource::Session(
                AwsCredentialSource::VaultStaticKey
            ))
        );
        let issued = world.sts.issued();
        log.line(format!("default issued: {issued:?}"));
        assert_eq!(issued.len(), 1);
        assert_eq!(issued[0].action, "AssumeRole");
        assert_eq!(issued[0].signer.as_deref(), Some(VAULT_KEY_ID));
        assert_eq!(world.ec2_signers(), vec![issued[0].access_key_id.clone()]);
        assert_launch_log_names(&log_text, "vault-static-key", &log);
        log.line("table without source: ok");
    }

    // A table naming a legacy value (`env`): the environment chain, by
    // choice, so it is named as such and not as the unconfigured fallback.
    {
        let world = World::new();
        let store = vault_store(
            &work.path().join("vault-env"),
            Some(&static_key_credential("aws-provisioner")),
        );
        let table = serde_json::json!({"source": "env"});
        let (orch, log_text) = launch(world.ambient_env(), world.config(&table), Some(store));
        assert!(!orch.mints_sessions());
        assert!(world.sts.server.captured().is_empty(), "no STS call");
        assert_eq!(world.ec2_signers(), vec![AMBIENT_KEY_ID.to_string()]);
        assert_launch_log_names(&log_text, "legacy env", &log);
        assert!(!log_text.contains(LEGACY_AMBIENT_LABEL), "{log_text}");
        log.line("table source env: ok");
    }
}

#[test]
fn aws_credential_source_neither_falls_back_to_labelled_legacy_ambient() {
    let log = TestLog::new("aws_credential_source_neither_falls_back_to_labelled_legacy_ambient");
    let work = tempfile::tempdir().unwrap();

    // Negative control of the first test: the same environment, and a vault
    // that holds an `aws-provisioner` credential only under another name.
    // Then a device with no vault at all.
    let other_name: Arc<dyn ProvisionerStore> = vault_store(
        &work.path().join("vault-other-name"),
        Some(&static_key_credential("another-account")),
    );
    for (case, store) in [("vault without it", Some(other_name)), ("no vault", None)] {
        let world = World::new();
        let (orch, log_text) = launch(
            world.ambient_env(),
            world.config(&serde_json::Value::Null),
            store,
        );
        log.line(format!("case: {case}"));
        assert_eq!(
            orch.credential_source(),
            Some(ResolvedCredentialSource::LegacyAmbient),
            "{case}"
        );
        assert!(!orch.mints_sessions(), "{case}");
        // No AssumeRole, no STS call of any kind.
        assert!(world.sts.issued().is_empty(), "{case}: no session minted");
        assert!(
            world.sts.server.captured().is_empty(),
            "{case}: no STS call"
        );
        // Vacuity guard of the first test: the environment key is accepted.
        assert_eq!(
            world.ec2_signers(),
            vec![AMBIENT_KEY_ID.to_string()],
            "{case}: the legacy chain signs with the environment key"
        );
        assert_launch_log_names(&log_text, "legacy-ambient (not contract-conformant)", &log);
        assert_eq!(
            LEGACY_AMBIENT_LABEL,
            "legacy-ambient (not contract-conformant)"
        );
    }
}
