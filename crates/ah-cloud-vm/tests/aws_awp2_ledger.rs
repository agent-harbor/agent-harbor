// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AWP2: the run's resource ledger (AWC-AREQ5 L1, AWC-AREQ7).
//! `specs/Cloud-VM-AWS-Account-Contract.md` § "The ledger",
//! `milestones/2026-11-25-AWS-Provisioning-Contract.milestones.org`.
//!
//! Mocks (`allowed_mocks`): AWS has no local mode for STS or EC2, so each is
//! the AWP1 recording endpoint (`support::aws_fakes`), here in its numbered
//! mode: every create answers with fresh ids (an instance with its root
//! volume and network interface, an image), as EC2 does, and the endpoint
//! keeps every id it returned. Requests are verified by recomputing their
//! SigV4 signatures. The vault is a real `ah_vault::Vault`, the ledger a real
//! file on a temporary directory, read back from disk with a fresh open; the
//! adapter, the minting, the ledger and the teardown are the production code.
//!
//! `aws_ledger_records_every_created_resource_before_the_create_returns`: a
//! launch of each shape (the enrollment launch and the plain user-data
//! launch) and an image of the first instance. Right after each create call
//! returns, before any other call, the test reads the ledger file from disk
//! and finds every id that create made, with its fields. Vacuity guard: the
//! ids the endpoint returned are exactly the `created` records walked (seven:
//! two instances, their volumes and interfaces, one image). Negative control:
//! a launch refused for an over-cap deadline leaves no ledger file.
//!
//! `aws_teardown_removes_what_only_the_ledger_knows`: one adapter creates an
//! instance and an image and is dropped; a fresh adapter of the same run,
//! knowing nothing in memory, tears the run down from the ledger alone:
//! `TerminateInstances` and `DeregisterImage` reach the endpoint for those
//! ids, and the ledger's closed list holds all four entries with the call and
//! the layer. A removal that fails is recorded as `teardown-failed` and stays
//! open until a later teardown closes it. Negative control: another run's
//! instance is not touched and its ledger is unchanged. Vacuity guard: the
//! same teardown over an empty ledger directory makes no delete call.
//!
//! `aws_ledger_reader_skips_a_torn_last_line`: a crash during an append
//! leaves a torn last line (half a record, or a whole one without its
//! newline); the reader keeps every earlier record and skips it, and the next
//! append starts on a fresh line.
//!
//! Falsifying mutations (performed by hand, recorded in the milestone file):
//! deferring the ledger write until after the create returned turns the
//! first test red; dropping the ledger from `teardown_run` turns the second
//! red.

#![cfg(unix)]

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use ah_cloud_vm::aws::{AwsEc2Config, AwsEc2Orchestrator, AwsEnvironment, AwsLaunchOptions};
use ah_cloud_vm::aws_ledger::{
    LedgerContents, LedgerEvent, LedgerRecord, RunLedger, ledger_file_name, read_ledger,
};
use ah_cloud_vm::aws_provisioner::{
    AwsProvisionerCredential, ProvisionerMaterial, ProvisionerMetadata, Secret,
    VaultProvisionerStore,
};
use ah_cloud_vm::aws_session::{
    AwsCredentialConfig, AwsCredentialSource, AwsSessionContext, CredentialSelection,
};
use ah_cloud_vm::aws_tags::{AwsLimits, DEFAULT_MAX_DEADLINE};
use ah_cloud_vm::{CloudOrchestrator, UserDataLaunch};
use ah_vault::Vault;
use ah_vm::{VmCreateOptions, VmOrchestrator};
use chrono::{DateTime, Utc};
use support::aws_fakes::{Ec2Fake, KeyRecord, StsFake, event_log, key_store};
use support::{TestLog, action_of, parse_form};

const ACCOUNT: &str = "123456789012";
const PROVISIONER_ROLE: &str = "arn:aws:iam::123456789012:role/ah-provisioner";
const VAULT_PASSPHRASE: &str = "awp2-ledger-vault-passphrase";
const STATIC_KEY_ID: &str = "AKIAAWP2LEDGER000001";
const STATIC_SECRET: &str = "awp2LedgerStaticSecretKeyValue0123456789";
const REGION: &str = "us-east-1";
/// The launch's instance lease id: the run id its session is narrowed to.
const LEASE_ID: &str = "lease-awp2-ledger-0001";
const SESSION_ID: &str = "sess-awp2-ledger-0001";

struct World {
    sts: StsFake,
    ec2: Ec2Fake,
    _vault_dir: tempfile::TempDir,
    ledger_dir: tempfile::TempDir,
    store: Arc<VaultProvisionerStore>,
}

impl World {
    fn new() -> Self {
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
        let ec2 = Ec2Fake::start_numbered(keys, events);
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

    /// The daemon's shared adapter (`vault-static-key`), its ledgers in
    /// `ledger_dir`.
    fn shared_adapter_in(&self, ledger_dir: &Path) -> AwsEc2Orchestrator {
        AwsEc2Orchestrator::from_session_credentials(
            AwsEnvironment {
                endpoint_sts: Some(self.sts.url().to_string()),
                region: Some(REGION.to_string()),
                ..AwsEnvironment::default()
            },
            AwsEc2Config {
                endpoint_override: Some(self.ec2.url().to_string()),
                credential: AwsCredentialConfig {
                    selection: CredentialSelection::Session(AwsCredentialSource::VaultStaticKey),
                    role_arn: Some(PROVISIONER_ROLE.to_string()),
                    rotate_after_days: 0,
                    ..AwsCredentialConfig::default()
                },
                limits: AwsLimits::default(),
                ledger_dir: Some(ledger_dir.to_path_buf()),
                // A configured security group (the contract's
                // `network.mode = given`), so the launches here create no
                // per-run group and the ledger holds what these tests count;
                // the per-run group's ledger entry is
                // `aws_teardown_proves_nothing_remains_and_reports_what_does`'s.
                launch: AwsLaunchOptions {
                    security_group_ids: vec!["sg-0awp2ledger".to_string()],
                    ..AwsLaunchOptions::default()
                },
                ..AwsEc2Config::default()
            },
            Some(self.store.clone()),
        )
        .expect("the shared adapter")
    }

    fn shared_adapter(&self) -> AwsEc2Orchestrator {
        self.shared_adapter_in(self.ledger_dir.path())
    }

    /// The ledger file of `run`.
    fn ledger_path(&self, run: &str) -> std::path::PathBuf {
        self.ledger_dir.path().join(ledger_file_name(run))
    }

    /// `run`'s ledger, read from disk with a fresh open.
    fn ledger(&self, run: &str) -> LedgerContents {
        read_ledger(&self.ledger_path(run)).expect("read the ledger")
    }

    /// The ids of the endpoint's requests for `action`, in order.
    fn ids_sent(&self, action: &str, field: &str) -> Vec<String> {
        self.ec2
            .requests()
            .iter()
            .filter(|r| action_of(r) == action)
            .filter_map(|r| parse_form(&r.body).get(field).cloned())
            .collect()
    }
}

fn vault_store_with(dir: &Path) -> Arc<VaultProvisionerStore> {
    let mut vault = Vault::open(dir);
    vault.create(VAULT_PASSPHRASE).expect("create the vault");
    let store = Arc::new(VaultProvisionerStore::new(vault));
    store
        .put(&AwsProvisionerCredential {
            name: "aws-provisioner".into(),
            metadata: ProvisionerMetadata {
                account_id: ACCOUNT.into(),
                role_arn: PROVISIONER_ROLE.into(),
                region: REGION.into(),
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

/// An enrollment payload of the shape the daemon sends.
fn bootstrap() -> ah_cloud_bootstrap::BootstrapPayload {
    use ah_cloud_bootstrap::{
        BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod,
    };
    BootstrapPayload::new(
        "ah-awp2-ledger-vm".to_string(),
        "org-awp2",
        "project-awp2",
        CreatorCredential {
            ssh_authorized_key: String::new(),
            ssh_from_cidrs: vec![],
            ssh_user: "admin".to_string(),
            purpose: "awp2-ledger".to_string(),
        },
        EnrollmentDetails {
            server_url: "https://ah.example.test".to_string(),
            fleet_url: None,
            server_spiffe_id: "spiffe://example.test/ah/serve".to_string(),
            server_tls_pin_sha256: "a".repeat(64),
            method: EnrollmentMethod::JwtToken,
            token: Some("bootstrap.jwt.token".to_string()),
            token_jti: Some("jti-0001".to_string()),
            token_expires_at: None,
            iid_attestor: None,
            feature_set_hint: vec![],
        },
    )
}

fn launch_context(lease: &str) -> AwsSessionContext {
    AwsSessionContext::for_launch(lease, Some(SESSION_ID)).expect("a valid launch context")
}

fn opts() -> VmCreateOptions<'static> {
    VmCreateOptions {
        name: Some("ah-awp2-ledger-vm"),
        image: "ami-0awp2base",
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        mounts: Vec::new(),
        ssh_user: None,
        cloud_init: None,
    }
}

fn lease_tags() -> BTreeMap<String, String> {
    [("ah-lease-id", LEASE_ID), ("ah-owner", "deployment-awp2")]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// The `created` record of `id` in `contents`, checked field by field.
fn assert_created(
    contents: &LedgerContents,
    kind: &str,
    id: &str,
    call: &str,
    parent: Option<&str>,
    window: (DateTime<Utc>, DateTime<Utc>),
) {
    let matching: Vec<&LedgerRecord> =
        contents.created().filter(|r| r.kind == kind && r.id == id).collect();
    assert_eq!(
        matching.len(),
        1,
        "the ledger holds {kind} {id} once: {contents:#?}"
    );
    let r = matching[0];
    assert_eq!(r.v, 1);
    assert_eq!(r.run, LEASE_ID, "{kind} {id}");
    assert_eq!(r.session.as_deref(), Some(SESSION_ID), "{kind} {id}");
    assert_eq!(r.region, REGION, "{kind} {id}");
    assert_eq!(r.call, call, "{kind} {id}");
    assert_eq!(r.parent.as_deref(), parent, "{kind} {id}");
    let at: DateTime<Utc> = r.at.parse().expect("`at` is RFC 3339");
    let low: DateTime<Utc> = window.0.format("%Y-%m-%dT%H:%M:%SZ").to_string().parse().unwrap();
    assert!(
        low <= at && at <= window.1,
        "{kind} {id} at {at} is inside the create's window"
    );
}

#[test]
fn aws_ledger_records_every_created_resource_before_the_create_returns() {
    let log = TestLog::new("aws_ledger_records_every_created_resource_before_the_create_returns");
    let world = World::new();
    let shared = world.shared_adapter();
    let launch = shared.for_launch(launch_context(LEASE_ID)).unwrap();
    let path = world.ledger_path(LEASE_ID);
    assert!(!path.exists(), "no ledger before the first create");

    // The enrollment launch. Right after it returns, before any other call,
    // the ledger on disk holds the instance and what came with it.
    let before = Utc::now();
    let vm1 = launch
        .create_vm_with_idempotency(
            &opts(),
            &bootstrap(),
            &lease_tags(),
            "client-token-ledger-1",
        )
        .expect("the enrollment launch");
    let after = Utc::now();
    let ledger = world.ledger(LEASE_ID);
    log.line(format!("after the enrollment launch {vm1}: {ledger:#?}"));
    assert_eq!(vm1, "i-0awp2l0001");
    assert_created(
        &ledger,
        "instance",
        &vm1,
        "RunInstances",
        None,
        (before, after),
    );
    assert_created(
        &ledger,
        "volume",
        "vol-0awp2l0001",
        "RunInstances",
        Some(&vm1),
        (before, after),
    );
    assert_created(
        &ledger,
        "network-interface",
        "eni-0awp2l0001",
        "RunInstances",
        Some(&vm1),
        (before, after),
    );

    // The plain user-data launch.
    let before = Utc::now();
    let vm2 = launch
        .create_vm_with_user_data(
            &opts(),
            &UserDataLaunch {
                user_data: "#!/bin/sh\ntrue\n".into(),
                flavor: Some("t3.small".into()),
                terminate_on_guest_shutdown: true,
            },
            &lease_tags(),
            "client-token-ledger-2",
        )
        .expect("the user-data launch");
    let after = Utc::now();
    let ledger = world.ledger(LEASE_ID);
    log.line(format!("after the user-data launch {vm2}: {ledger:#?}"));
    assert_eq!(vm2, "i-0awp2l0002");
    assert_created(
        &ledger,
        "instance",
        &vm2,
        "RunInstances",
        None,
        (before, after),
    );
    assert_created(
        &ledger,
        "volume",
        "vol-0awp2l0002",
        "RunInstances",
        Some(&vm2),
        (before, after),
    );
    assert_created(
        &ledger,
        "network-interface",
        "eni-0awp2l0002",
        "RunInstances",
        Some(&vm2),
        (before, after),
    );

    // An image of the first instance.
    let before = Utc::now();
    let image = launch.finalize_as_image(&vm1, "ah-awp2-ledger-image").expect("the image");
    let after = Utc::now();
    let ledger = world.ledger(LEASE_ID);
    log.line(format!("after the image {image}: {ledger:#?}"));
    assert_eq!(image, "ami-0awp2l0003");
    assert_created(
        &ledger,
        "image",
        &image,
        "CreateImage",
        Some(&vm1),
        (before, after),
    );

    // Vacuity guard: the ids the endpoint returned are exactly the created
    // records walked, and the endpoint made the three creates.
    let returned: BTreeSet<(String, String)> = world.ec2.created_ids().into_iter().collect();
    let recorded: BTreeSet<(String, String)> =
        ledger.created().map(|r| (r.kind.clone(), r.id.clone())).collect();
    assert_eq!(returned.len(), 7, "{returned:?}");
    assert_eq!(recorded, returned);
    assert_eq!(ledger.created().count(), 7, "each id recorded once");
    let creates = world
        .ec2
        .requests()
        .iter()
        .filter(|r| matches!(action_of(r).as_str(), "RunInstances" | "CreateImage"))
        .count();
    assert_eq!(creates, 3);
    assert_eq!(ledger.skipped_lines, 0);
    assert!(ledger.closed().next().is_none(), "nothing is closed yet");

    // The file: one record per line, every line ended, owner-only.
    let bytes = std::fs::read(&path).unwrap();
    assert!(bytes.ends_with(b"\n"));
    assert_eq!(bytes.iter().filter(|b| **b == b'\n').count(), 7);
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the ledger is the user's own: {mode:o}");
    }

    // Negative control: a launch refused before any call (a deadline over
    // the cap) leaves no ledger file for its run.
    let refused_run = "lease-awp2-ledger-refused";
    let requests_before = world.ec2.requests().len();
    let over = Utc::now()
        + chrono::Duration::from_std(DEFAULT_MAX_DEADLINE).unwrap()
        + chrono::Duration::seconds(60);
    let refused = shared
        .for_launch(launch_context(refused_run))
        .unwrap()
        .with_deadline(over)
        .err()
        .expect("a deadline past the cap is refused");
    log.line(format!("refused: {refused}"));
    assert_eq!(world.ec2.requests().len(), requests_before);
    assert!(
        !world.ledger_path(refused_run).exists(),
        "a refused launch leaves no ledger"
    );

    // A ledger that cannot be written refuses the launch before AWS is asked
    // to create anything: a read-only ledger directory, and a legal run id
    // whose escaped file name is over the file system's name limit.
    let read_only = tempfile::tempdir().unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(read_only.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
    }
    let requests_before = world.ec2.requests().len();
    let unwritable = world
        .shared_adapter_in(read_only.path())
        .for_launch(launch_context("lease-awp2-ledger-read-only"))
        .unwrap()
        .create_vm(&opts());
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(read_only.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let unwritable = unwritable.expect_err("a read-only ledger directory refuses the launch");
    log.line(format!("read-only ledger: {unwritable}"));
    assert!(
        unwritable.to_string().contains("nothing was created"),
        "{unwritable}"
    );
    let long_run = format!("lease-{}", ".".repeat(100));
    let too_long = shared
        .for_launch(launch_context(&long_run))
        .unwrap()
        .create_vm(&opts())
        .expect_err("a ledger file name over the limit refuses the launch");
    log.line(format!("long run id: {too_long}"));
    assert!(
        too_long.to_string().contains("nothing was created"),
        "{too_long}"
    );
    let actions: Vec<String> =
        world.ec2.requests()[requests_before..].iter().map(action_of).collect();
    assert!(
        !actions.iter().any(|a| a == "RunInstances"),
        "no create was sent: {actions:?}"
    );
    assert_eq!(world.ec2.created_ids().len(), 7);
}

#[test]
fn aws_teardown_removes_what_only_the_ledger_knows() {
    let log = TestLog::new("aws_teardown_removes_what_only_the_ledger_knows");
    let world = World::new();
    let shared = world.shared_adapter();

    // One adapter of the run creates an instance and an image, then is gone:
    // nothing about them is left in memory.
    let (vm, image) = {
        let launch = shared.for_launch(launch_context(LEASE_ID)).unwrap();
        let vm = launch.create_vm(&opts()).expect("the launch");
        let image = launch.finalize_as_image(&vm, "ah-awp2-teardown").expect("the image");
        (vm, image)
    };
    // Another run's instance, which this run's teardown must not touch.
    let other_run = "lease-awp2-ledger-other";
    let other_vm = shared
        .for_launch(launch_context(other_run))
        .unwrap()
        .create_vm(&opts())
        .expect("the other run's launch");
    let other_before = std::fs::read(world.ledger_path(other_run)).unwrap();
    log.line(format!("created {vm}, {image}; other run {other_vm}"));

    // Vacuity guard: a teardown of the same run over an empty ledger
    // directory has nothing to delete and calls nothing.
    let empty = tempfile::tempdir().unwrap();
    let requests_before = world.ec2.requests().len();
    let report = world
        .shared_adapter_in(empty.path())
        .for_launch(launch_context(LEASE_ID))
        .unwrap()
        .teardown_run(&[])
        .expect("an empty teardown");
    assert!(
        report.terminated.is_empty() && report.deregistered.is_empty(),
        "{report:?}"
    );
    let new_actions: Vec<String> =
        world.ec2.requests()[requests_before..].iter().map(action_of).collect();
    assert!(
        !new_actions.iter().any(|a| a == "TerminateInstances" || a == "DeregisterImage"),
        "{new_actions:?}"
    );

    // A removal that fails is recorded and stays open.
    world.ec2.refuse_deregister(&image, true);
    let fresh = shared.for_launch(launch_context(LEASE_ID)).unwrap();
    let report = fresh.teardown_run(&[]).expect("the teardown ran");
    log.line(format!("teardown with a refused image: {report:#?}"));
    assert!(!report.succeeded());
    assert_eq!(report.terminated, [vm.as_str()]);
    assert!(
        report.failed.iter().any(|f| f.contains(&image)),
        "{report:?}"
    );
    let ledger = world.ledger(LEASE_ID);
    assert!(
        ledger.records.iter().any(|r| r.event == LedgerEvent::TeardownFailed
            && r.id == image
            && r.call == "DeregisterImage"
            && r.error.as_deref().is_some_and(|e| e.contains("503"))),
        "{ledger:#?}"
    );
    let open: Vec<&str> = ledger.open().iter().map(|r| r.id.as_str()).collect();
    assert_eq!(open, [image.as_str()], "only the refused image is open");

    // The retry, by a fresh adapter again, closes it.
    world.ec2.refuse_deregister(&image, false);
    let report = shared
        .for_launch(launch_context(LEASE_ID))
        .unwrap()
        .teardown_run(&[])
        .expect("the retried teardown");
    log.line(format!("retried teardown: {report:#?}"));
    assert!(report.succeeded(), "{report:?}");
    assert!(
        report.terminated.is_empty(),
        "the instance is closed already"
    );
    assert_eq!(report.deregistered, [image.as_str()]);
    assert!(report.still_open.is_empty(), "{report:?}");

    // The endpoint terminated and deregistered what the ledger named.
    assert_eq!(
        world.ids_sent("TerminateInstances", "InstanceId.1"),
        [vm.as_str()]
    );
    assert_eq!(
        world.ids_sent("DeregisterImage", "ImageId"),
        [image.clone(), image.clone()]
    );

    // The closed list: all four of the run's entries, with call and layer.
    let ledger = world.ledger(LEASE_ID);
    log.line(format!("final ledger: {ledger:#?}"));
    let closed: BTreeMap<(String, String), (String, Option<String>)> = ledger
        .closed()
        .map(|r| {
            (
                (r.kind.clone(), r.id.clone()),
                (r.call.clone(), r.layer.clone()),
            )
        })
        .collect();
    let teardown = Some("teardown".to_string());
    let expected: BTreeMap<(String, String), (String, Option<String>)> = [
        ("instance", vm.as_str(), "TerminateInstances"),
        ("volume", "vol-0awp2l0001", "TerminateInstances"),
        ("network-interface", "eni-0awp2l0001", "TerminateInstances"),
        ("image", image.as_str(), "DeregisterImage"),
    ]
    .into_iter()
    .map(|(k, id, call)| {
        (
            (k.to_string(), id.to_string()),
            (call.to_string(), teardown.clone()),
        )
    })
    .collect();
    assert_eq!(closed, expected);
    assert!(ledger.open().is_empty());

    // Negative control: the other run's instance was not terminated and its
    // ledger is byte for byte what it was.
    assert!(!world.ids_sent("TerminateInstances", "InstanceId.1").contains(&other_vm));
    assert_eq!(
        std::fs::read(world.ledger_path(other_run)).unwrap(),
        other_before
    );
}

#[test]
fn aws_ledger_reader_skips_a_torn_last_line() {
    let log = TestLog::new("aws_ledger_reader_skips_a_torn_last_line");
    let dir = tempfile::tempdir().unwrap();
    let ledger = RunLedger::new(&dir.path().join("cloud/aws/ledger"), "lease-torn/1");
    assert!(
        ledger.path().ends_with("lease-torn%2F1.jsonl"),
        "{}",
        ledger.path().display()
    );
    let record = |id: &str| {
        LedgerRecord::created(
            "lease-torn/1",
            "s",
            "instance",
            id,
            REGION,
            "RunInstances",
            None,
        )
    };
    ledger.append(&[record("i-1"), record("i-2")]).unwrap();

    // A crash in the middle of the next append: half a record, no newline.
    let whole = serde_json::to_string(&record("i-3")).unwrap();
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(ledger.path()).unwrap();
        f.write_all(&whole.as_bytes()[..whole.len() / 2]).unwrap();
    }
    let read = ledger.read().unwrap();
    log.line(format!("after the torn append: {read:#?}"));
    let ids: Vec<&str> = read.records.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["i-1", "i-2"], "every earlier record is intact");
    assert_eq!(read.skipped_lines, 1, "the torn line is skipped");

    // The next append starts on its own line: the torn bytes stay a skipped
    // line of their own and the new record reads back whole.
    ledger.append(&[record("i-4")]).unwrap();
    let read = ledger.read().unwrap();
    log.line(format!("after the next append: {read:#?}"));
    let ids: Vec<&str> = read.records.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["i-1", "i-2", "i-4"]);
    assert_eq!(read.skipped_lines, 1);

    // A crash between a whole record and its newline: the record parses,
    // but it was never acknowledged (the create returns only after the
    // newline is synced), so it is skipped too.
    let unended = RunLedger::new(dir.path(), "lease-unended");
    unended.append(&[record("i-6")]).unwrap();
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(unended.path()).unwrap();
        f.write_all(serde_json::to_string(&record("i-7")).unwrap().as_bytes()).unwrap();
    }
    let read = unended.read().unwrap();
    log.line(format!("a whole record without its newline: {read:#?}"));
    let ids: Vec<&str> = read.records.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["i-6"], "an unended record is not acknowledged");
    assert_eq!(read.skipped_lines, 1);

    // Negative control: a well-formed ledger skips nothing.
    let clean = RunLedger::new(dir.path(), "lease-clean");
    clean.append(&[record("i-5")]).unwrap();
    assert_eq!(clean.read().unwrap().skipped_lines, 0);
    // A missing ledger reads as empty.
    assert_eq!(
        RunLedger::new(dir.path(), "lease-absent").read().unwrap(),
        LedgerContents::default()
    );
}
