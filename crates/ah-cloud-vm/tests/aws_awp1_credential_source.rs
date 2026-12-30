// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AWP1: the compatibility rule of `credential.source`, as the manager
//! decided it on 2026-11-27 (`specs/Cloud-VM-AWS-Account-Contract.md`, the
//! parameter table and "Credential details" → "Configuration"):
//!
//! 1. with no `[cloud.aws.credential]` table, the contract's default
//!    `vault-static-key` wins whenever the vault holds a credential of kind
//!    `aws-provisioner`, even when the environment also carries AWS keys;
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
//! Negative control: the same environment and an initialized vault whose only
//! credential is called `aws-provisioner` but is of another kind resolve to
//! the labelled legacy chain, with no STS call at all. (Until AWP2 this case
//! was an `aws-provisioner` credential under another name; the credential is
//! now found by kind, so that vault launches through it, as the AWP2 tests
//! below show.)
//! Falsifying mutation (performed by hand, recorded in the milestone file):
//! consulting the environment before the vault in
//! `AwsEc2Orchestrator::from_credential_config` (`aws.rs`) turns the first
//! test red.
//!
//! # AWP2: the vault credential is found by kind
//!
//! The manager's decision of 2026-11-27 (milestone AWP2, first deliverable):
//! the adapter uses the vault's credentials of kind `aws-provisioner`
//! whatever their names, because `ah credentials push --kind aws-provisioner
//! --account <label>` seals the credential under the operator's label. One
//! credential of the kind is used; several need `credential.vault-name`, and
//! otherwise the adapter is not built and the error names them, before any
//! STS or EC2 call; a pin the vault does not hold is an error naming it. The
//! last three tests of this file verify it, with the same endpoints and a
//! real vault holding two distinct keys the endpoints both accept, so the
//! signer of the `AssumeRole` tells which credential was used.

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
/// A second vault credential's key (AWP2: two credentials of the kind).
const SECOND_VAULT_KEY_ID: &str = "AKIAAWPSOURCEVAULT02";
const SECOND_VAULT_SECRET: &str = "awp2SourceSecondVaultStaticSecretKey0123";
/// The operator's labels the AWP2 tests seal credentials under, as
/// `ah credentials push --kind aws-provisioner --account <label>` does.
const LABEL_PROD: &str = "acme-prod";
const LABEL_STAGING: &str = "acme-staging";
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
            SECOND_VAULT_KEY_ID,
            SECOND_VAULT_SECRET,
            "arn:aws:iam::123456789012:user/ah-staging",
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
            credential: AwsCredentialConfig::from_config_table(credential_table)
                .expect("the table parses"),
            session: Some(AwsSessionContext::new("run-awp1-source", "sess-awp1-source").unwrap()),
            ..self.ec2.config()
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
    vault_store_with(
        dir,
        &credential.into_iter().cloned().collect::<Vec<_>>(),
        &[],
    )
}

/// A service credential of another kind than `aws-provisioner`, sealed the
/// way `ah credentials add --service` seals one: `(name, service)`.
type OtherCredential<'a> = (&'a str, &'a str);

/// A real vault on `dir`, holding every credential of `provisioners` and,
/// sealed directly through the vault, a bearer token for each of `others`.
fn vault_store_with(
    dir: &Path,
    provisioners: &[AwsProvisionerCredential],
    others: &[OtherCredential<'_>],
) -> Arc<VaultProvisionerStore> {
    let mut vault = Vault::open(dir);
    vault.create(VAULT_PASSPHRASE).expect("create the vault");
    for (name, service) in others {
        let payload = serde_json::json!({
            "name": name,
            "service": service,
            "kind": "bearer_token",
            "secret": "awp2-a-token-of-another-kind",
        });
        vault
            .seal_service_credential(name, service, payload.to_string().as_bytes())
            .expect("seal the other credential");
    }
    let store = Arc::new(VaultProvisionerStore::new(vault));
    for credential in provisioners {
        store.put(credential).expect("seal the credential");
    }
    store
}

/// Remove the credential `name` from the vault on `dir` through a second
/// handle on it, as another `ah credentials` process would.
fn remove_from_vault(dir: &Path, name: &str) {
    let mut vault = Vault::open(dir);
    vault.unlock(VAULT_PASSPHRASE).expect("unlock the vault");
    assert!(
        vault
            .remove_service_credential(name, ah_cloud_vm::aws_provisioner::SERVICE)
            .expect("remove the credential"),
        "`{name}` was in the vault"
    );
}

/// The vault's static-key credential under `name`. Created now, so the
/// mint-time rotation (30 days by default) never runs here.
fn static_key_credential(name: &str) -> AwsProvisionerCredential {
    static_key_credential_with(name, VAULT_KEY_ID, VAULT_SECRET)
}

/// A static-key credential under `name` holding the key `key_id`.
fn static_key_credential_with(name: &str, key_id: &str, secret: &str) -> AwsProvisionerCredential {
    AwsProvisionerCredential {
        name: name.into(),
        metadata: ProvisionerMetadata {
            account_id: ACCOUNT.into(),
            role_arn: PROVISIONER_ROLE.into(),
            region: "us-east-1".into(),
            key_id: key_id.into(),
            created_at: chrono::Utc::now(),
            rotated_at: None,
        },
        material: ProvisionerMaterial::StaticKey {
            access_key_id: key_id.into(),
            secret_access_key: Secret::new(secret),
        },
    }
}

/// The two credentials of kind `aws-provisioner` the AWP2 tests seal, under
/// the operator's labels and with distinct keys.
fn two_labelled_credentials() -> [AwsProvisionerCredential; 2] {
    [
        static_key_credential_with(LABEL_PROD, VAULT_KEY_ID, VAULT_SECRET),
        static_key_credential_with(LABEL_STAGING, SECOND_VAULT_KEY_ID, SECOND_VAULT_SECRET),
    ]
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

/// Build the adapter where it is expected to be refused, and return the
/// refusal's text.
fn refused(
    env: AwsEnvironment,
    config: AwsEc2Config,
    store: Option<Arc<dyn ProvisionerStore>>,
) -> String {
    match AwsEc2Orchestrator::from_credential_config(env, config, store) {
        Ok(orch) => panic!(
            "the adapter was built, resolving to {:?}",
            orch.credential_source()
        ),
        Err(e) => e.to_string(),
    }
}

/// Neither endpoint received any request.
fn assert_no_call(world: &World, case: &str) {
    assert!(
        world.sts.server.captured().is_empty(),
        "{case}: no STS call"
    );
    assert!(world.ec2.requests().is_empty(), "{case}: no EC2 call");
}

/// The adapter minted one session with `AssumeRole` signed by the vault key
/// `key_id`, and signed its EC2 call with that session; the launch log names
/// `vault-static-key`.
fn assert_minted_with(
    world: &World,
    orch: &AwsEc2Orchestrator,
    log_text: &str,
    key_id: &str,
    log: &TestLog,
) {
    assert_eq!(
        orch.credential_source(),
        Some(ResolvedCredentialSource::Session(
            AwsCredentialSource::VaultStaticKey
        ))
    );
    let issued = world.sts.issued();
    log.line(format!("issued: {issued:?}"));
    assert_eq!(issued.len(), 1, "one session minted");
    assert_eq!(issued[0].action, "AssumeRole");
    assert_eq!(issued[0].signer.as_deref(), Some(key_id));
    assert!(issued[0].form.contains_key("Policy"), "narrowed to the run");
    assert_eq!(world.ec2_signers(), vec![issued[0].access_key_id.clone()]);
    assert_launch_log_names(log_text, "vault-static-key", log);
    assert!(!log_text.contains(LEGACY_AMBIENT_LABEL), "{log_text}");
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
    // whose only credential has the name `aws-provisioner` but another kind
    // (the credential is found by kind since AWP2, so a name proves nothing).
    // Then a device with no vault at all.
    let other_kind: Arc<dyn ProvisionerStore> = vault_store_with(
        &work.path().join("vault-other-kind"),
        &[],
        &[("aws-provisioner", ah_cloud_vm::aws_provisioner::SERVICE)],
    );
    for (case, store) in [("vault without it", Some(other_kind)), ("no vault", None)] {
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

// AWP2: the vault credential is found by kind.

#[test]
fn aws_credential_source_uses_the_one_vault_credential_of_its_kind() {
    let log = TestLog::new("aws_credential_source_uses_the_one_vault_credential_of_its_kind");
    let work = tempfile::tempdir().unwrap();

    // One credential of the kind, sealed under the operator's label, next to
    // an unrelated service credential; no table, then a table that names no
    // credential. The environment exports a key the endpoints accept
    // (vacuity guard): a fallback to the legacy chain would succeed with it.
    for (case, table) in [
        ("no table", serde_json::Value::Null),
        (
            "table without vault-name",
            serde_json::json!({"region": "us-east-1"}),
        ),
    ] {
        log.line(format!("case: {case}"));
        let world = World::new();
        let store = vault_store_with(
            &work.path().join(format!("vault-one-{}", case.replace(' ', "-"))),
            &[static_key_credential(LABEL_PROD)],
            &[("figma-pat", "figma")],
        );
        assert_eq!(store.names_of_kind().unwrap(), vec![LABEL_PROD.to_string()]);
        let (orch, log_text) = launch(world.ambient_env(), world.config(&table), Some(store));
        assert_minted_with(&world, &orch, &log_text, VAULT_KEY_ID, &log);
        assert_eq!(
            world.sts.issued()[0].form.get("RoleArn").map(String::as_str),
            Some(PROVISIONER_ROLE)
        );
    }

    // Negative control: the only credential under that label is of another
    // kind (sealed under the `aws` service, so only its kind tells it
    // apart). The legacy chain runs, with no STS call, and EC2 accepts the
    // environment key: the vacuity guard's key really works.
    let world = World::new();
    let store = vault_store_with(
        &work.path().join("vault-label-other-kind"),
        &[],
        &[(LABEL_PROD, ah_cloud_vm::aws_provisioner::SERVICE)],
    );
    assert!(store.names_of_kind().unwrap().is_empty());
    let (orch, log_text) = launch(
        world.ambient_env(),
        world.config(&serde_json::Value::Null),
        Some(store),
    );
    assert_eq!(
        orch.credential_source(),
        Some(ResolvedCredentialSource::LegacyAmbient)
    );
    assert!(world.sts.server.captured().is_empty(), "no STS call");
    assert_eq!(world.ec2_signers(), vec![AMBIENT_KEY_ID.to_string()]);
    assert_launch_log_names(&log_text, LEGACY_AMBIENT_LABEL, &log);
}

/// A vault object under an AWS id that holds another credential fails the launch. The environment's key
/// works, so a launch that passed the object over would succeed with it.
#[test]
fn aws_credential_source_refuses_an_object_that_holds_another_credential() {
    let log = TestLog::new("aws_credential_source_refuses_an_object_that_holds_another_credential");
    let work = tempfile::tempdir().unwrap();
    const OTHER_NAME: &str = "another-name";
    const OTHER_SECRET: &str = "a-secret-of-another-credential";
    let payload = |name: &str, service: &str, kind: &str| {
        serde_json::json!({"name": name, "service": service, "kind": kind, "secret": OTHER_SECRET})
            .to_string()
    };
    let tables = [
        ("no table", serde_json::Value::Null),
        (
            "a table that names no credential",
            serde_json::json!({"region": "us-east-1"}),
        ),
    ];
    for (index, (what, sealed)) in [
        (
            "another service",
            payload(OTHER_NAME, "figma", "bearer_token"),
        ),
        ("another name", payload(OTHER_NAME, "aws", "bearer_token")),
        (
            "another aws-provisioner",
            payload(OTHER_NAME, "aws", "aws-provisioner"),
        ),
        (
            "no name and no service",
            serde_json::json!({"kind": "aws-provisioner", "secret": OTHER_SECRET}).to_string(),
        ),
        (
            "no credential at all",
            serde_json::json!(OTHER_SECRET).to_string(),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        for (table_index, (case, table)) in tables.iter().enumerate() {
            let case = format!("{what}, {case}");
            let world = World::new();
            let dir = work.path().join(format!("vault-{index}-{table_index}"));
            let mut vault = Vault::open(&dir);
            vault.create(VAULT_PASSPHRASE).expect("create the vault");
            let service = ah_cloud_vm::aws_provisioner::SERVICE;
            vault
                .seal_service_credential(LABEL_PROD, service, sealed.as_bytes())
                .expect("seal");
            let store = Arc::new(VaultProvisionerStore::new(vault));
            let error = refused(
                world.ambient_env(),
                world.config(table),
                Some(store.clone()),
            );
            log.line(format!("{case}: {error}"));
            for needle in [
                ah_vault::svc_object_id(LABEL_PROD, service).as_str(),
                "ah credentials aws add",
            ] {
                assert!(error.contains(needle), "{case}: `{needle}` in: {error}");
            }
            assert!(
                !error.contains(OTHER_NAME) && !error.contains(OTHER_SECRET),
                "{case}: {error}"
            );
            assert_no_call(&world, &case);
            // Named in the configuration it is refused too, when it is loaded.
            let error = store.load(LABEL_PROD).expect_err("not loaded").to_string();
            assert!(error.contains("ah credentials aws add"), "{case}: {error}");
            assert!(
                !error.contains(OTHER_NAME) && !error.contains(OTHER_SECRET),
                "{case}: {error}"
            );
            // Control: with the right credential saved there again, the same launch works.
            store.put(&static_key_credential(LABEL_PROD)).expect("save it again");
            let (orch, log_text) = launch(world.ambient_env(), world.config(table), Some(store));
            assert_minted_with(&world, &orch, &log_text, VAULT_KEY_ID, &log);
        }
    }
}

#[test]
fn aws_credential_source_refuses_two_vault_credentials_of_its_kind() {
    let log = TestLog::new("aws_credential_source_refuses_two_vault_credentials_of_its_kind");
    let work = tempfile::tempdir().unwrap();

    // Two credentials of the kind, and no table or tables that name neither:
    // the adapter is not built, the error names both and says how to choose,
    // and neither endpoint is called.
    for (case, table) in [
        ("no table", serde_json::Value::Null),
        (
            "table without source",
            serde_json::json!({"region": "us-east-1"}),
        ),
        (
            "table with vault-static-key",
            serde_json::json!({"source": "vault-static-key"}),
        ),
        (
            "table with roles-anywhere",
            serde_json::json!({
                "source": "roles-anywhere",
                "roles-anywhere": {"role-arn": "arn:aws:iam::123456789012:role/ah-entry"},
            }),
        ),
    ] {
        log.line(format!("case: {case}"));
        let world = World::new();
        let store = vault_store_with(
            &work.path().join(format!("vault-two-{}", case.replace(' ', "-"))),
            &two_labelled_credentials(),
            &[],
        );
        let error = refused(world.ambient_env(), world.config(&table), Some(store));
        log.line(format!("{case}: {error}"));
        for needle in [
            "`acme-prod`",
            "`acme-staging`",
            "vault-name",
            "[cloud.aws.credential]",
        ] {
            assert!(error.contains(needle), "{case}: `{needle}` in: {error}");
        }
        assert_no_call(&world, case);
    }

    // Negative control: the same vault with one of the two removed launches
    // through the remaining one.
    let world = World::new();
    let dir = work.path().join("vault-two-then-one");
    let store = vault_store_with(&dir, &two_labelled_credentials(), &[]);
    remove_from_vault(&dir, LABEL_PROD);
    let (orch, log_text) = launch(
        world.ambient_env(),
        world.config(&serde_json::Value::Null),
        Some(store),
    );
    assert_minted_with(&world, &orch, &log_text, SECOND_VAULT_KEY_ID, &log);
}

#[test]
fn aws_credential_source_uses_the_vault_credential_the_table_names() {
    let log = TestLog::new("aws_credential_source_uses_the_vault_credential_the_table_names");
    let work = tempfile::tempdir().unwrap();

    // Vacuity guard: the two credentials hold distinct keys, and the
    // endpoints accept both.
    assert_ne!(VAULT_KEY_ID, SECOND_VAULT_KEY_ID);
    {
        let world = World::new();
        let keys = world.keys.lock().unwrap();
        assert!(keys.contains_key(VAULT_KEY_ID) && keys.contains_key(SECOND_VAULT_KEY_ID));
    }

    // Pinning either one uses it (both spellings of the key), and the other
    // key never signs.
    for (key, pinned, signer, other) in [
        ("vault-name", LABEL_PROD, VAULT_KEY_ID, SECOND_VAULT_KEY_ID),
        (
            "vault_name",
            LABEL_STAGING,
            SECOND_VAULT_KEY_ID,
            VAULT_KEY_ID,
        ),
    ] {
        log.line(format!("pin {key} = {pinned}"));
        let world = World::new();
        let store = vault_store_with(
            &work.path().join(format!("vault-pin-{pinned}")),
            &two_labelled_credentials(),
            &[],
        );
        let table = serde_json::json!({ key: pinned });
        let (orch, log_text) = launch(world.ambient_env(), world.config(&table), Some(store));
        assert_minted_with(&world, &orch, &log_text, signer, &log);
        for req in world.sts.server.captured().iter().chain(world.ec2.requests().iter()) {
            assert!(
                !req.headers.values().any(|v| v.contains(other)),
                "the unpinned key `{other}` signs nothing: {:?}",
                req.headers
            );
        }
    }

    // Negative control: a pin the vault does not hold fails naming it, and
    // makes no call.
    let world = World::new();
    let store = vault_store_with(
        &work.path().join("vault-pin-missing"),
        &two_labelled_credentials(),
        &[],
    );
    let error = refused(
        world.ambient_env(),
        world.config(&serde_json::json!({"vault-name": "acme-missing"})),
        Some(store),
    );
    log.line(format!("missing pin: {error}"));
    assert!(error.contains("`acme-missing`"), "{error}");
    assert_no_call(&world, "missing pin");
}
