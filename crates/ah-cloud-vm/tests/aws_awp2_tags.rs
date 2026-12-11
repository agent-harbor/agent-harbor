// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AWP2: every resource the AWS adapter creates carries the contract's tags
//! in the create call itself (AWC-AREQ4), and a requested deadline beyond
//! `limits.max_deadline` is refused before any AWS call (AWC-AREQ5 L5 as
//! amended). `specs/Cloud-VM-AWS-Account-Contract.md`,
//! `milestones/2026-11-25-AWS-Provisioning-Contract.milestones.org`.
//!
//! Mocks (`allowed_mocks`): AWS has no local mode for STS or EC2, so each is
//! the AWP1 recording endpoint (`support::aws_fakes`). Every request is
//! verified by recomputing its SigV4 signature, STS requires a session policy
//! and a one-hour-at-most duration, and both record what they received. The
//! vault is a real `ah_vault::Vault` on a temp directory; the adapter, the
//! session minting and the tagging are the production code. The launch goes
//! through the shared adapter's `for_launch` exactly as the daemon's does.
//!
//! `aws_adapter_tags_every_created_resource_at_creation`: a launch of each
//! shape (the enrollment launch and the plain user-data launch), an image of
//! the instance, and the teardown. Vacuity guard: the endpoint's own count of
//! create calls equals the number the assertions walk, and each create's
//! resource types are the full set it creates. Negative control: a request
//! for a deadline over the cap is refused before any call.
//!
//! `aws_launch_refuses_a_deadline_beyond_the_cap`: the cap is counted from
//! the request; one second over it is refused with a diagnostic naming
//! `limits.max_deadline`, exactly at it and one second inside it proceed, and
//! the proceeding launch's create carries that deadline. A configured cap
//! replaces the default. Vacuity guard: the endpoint's count shows the
//! proceeding launches made their create calls and the refused ones none.
//!
//! `aws_launch_without_a_deadline_takes_the_cap_as_its_deadline` (the
//! manager's decision of 2026-12-03): a launch whose request names no
//! deadline tags its creates with the request time plus
//! `limits.max_deadline`, and the launch log names that default. Vacuity
//! guard: the endpoint recorded the creates the assertions walk, and the
//! default tracks a configured cap (thirty minutes), so it is not a constant.
//! Negative control: a launch that names its own deadline carries that one,
//! and the log names no default.
//!
//! Falsifying mutations (performed by hand, recorded in the milestone file):
//! moving the image's tags from `CreateImage` to a later `CreateTags` turns
//! the first test red; skipping the cap comparison turns the second red;
//! dropping the default deadline turns the third red.

#![cfg(unix)]

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_cloud_vm::aws::{AwsEc2Config, AwsEc2Orchestrator, AwsEnvironment};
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
const VAULT_PASSPHRASE: &str = "awp2-tags-vault-passphrase";
const STATIC_KEY_ID: &str = "AKIAAWP2TAGS00000001";
const STATIC_SECRET: &str = "awp2TagsStaticSecretKeyValue0123456789ab";
/// The launch's instance lease id: the run id its session is narrowed to.
const LEASE_ID: &str = "lease-awp2-jti-0001";
const SESSION_ID: &str = "sess-awp2-0001";

/// Every EC2 action that creates a resource (the provisioner policy's create
/// actions, `contrib/terraform/aws-session-provisioning/policies.tf`, plus
/// `CopyImage` and `CreateSnapshots`).
const CREATE_ACTIONS: &[&str] = &[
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

/// The resource types each create call makes, all of which must be tagged
/// in it.
fn created_types(action: &str) -> BTreeSet<&'static str> {
    match action {
        "RunInstances" => ["instance", "volume", "network-interface"].into(),
        "CreateImage" => ["image", "snapshot"].into(),
        // The per-run security group of a contract launch with no configured
        // groups (AWP2's launch parameters).
        "CreateSecurityGroup" => ["security-group"].into(),
        other => panic!("the adapter made an unexpected create call {other}"),
    }
}

struct World {
    sts: StsFake,
    ec2: Ec2Fake,
    _vault_dir: tempfile::TempDir,
    /// The run ledgers' directory, so no launch writes to the user's state.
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

    /// The daemon's shared adapter: the contract's default source
    /// (`vault-static-key`), built for no launch.
    fn shared_adapter(&self, limits: AwsLimits) -> AwsEc2Orchestrator {
        AwsEc2Orchestrator::from_session_credentials(
            AwsEnvironment {
                endpoint_sts: Some(self.sts.url().to_string()),
                region: Some("us-east-1".to_string()),
                ..AwsEnvironment::default()
            },
            AwsEc2Config {
                endpoint_override: Some(self.ec2.url().to_string()),
                credential: AwsCredentialConfig {
                    selection: CredentialSelection::Session(AwsCredentialSource::VaultStaticKey),
                    role_arn: Some(PROVISIONER_ROLE.to_string()),
                    // The key is young: no rotation at mint time.
                    rotate_after_days: 0,
                    ..AwsCredentialConfig::default()
                },
                limits,
                ledger_dir: Some(self.ledger_dir.path().to_path_buf()),
                ..AwsEc2Config::default()
            },
            Some(self.store.clone()),
        )
        .expect("the shared adapter")
    }

    /// The number of create calls the endpoint received.
    fn create_calls(&self) -> usize {
        self.ec2
            .requests()
            .iter()
            .filter(|r| CREATE_ACTIONS.contains(&action_of(r).as_str()))
            .count()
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

/// An enrollment payload of the shape the daemon sends.
fn bootstrap() -> ah_cloud_bootstrap::BootstrapPayload {
    use ah_cloud_bootstrap::{
        BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod,
    };
    BootstrapPayload::new(
        "ah-awp2-vm".to_string(),
        "org-awp2",
        "project-awp2",
        CreatorCredential {
            ssh_authorized_key: String::new(),
            ssh_from_cidrs: vec![],
            ssh_user: "admin".to_string(),
            purpose: "awp2-tags".to_string(),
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
        name: Some("ah-awp2-vm"),
        image: "ami-0awp2base",
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        mounts: Vec::new(),
        ssh_user: None,
        cloud_init: None,
    }
}

/// `TagSpecification.N` of a create request, as resource type to its tags
/// (in order, duplicates kept so the test can refuse them).
fn tag_specifications(form: &BTreeMap<String, String>) -> BTreeMap<String, Vec<(String, String)>> {
    let mut out = BTreeMap::new();
    for spec in 1.. {
        let Some(kind) = form.get(&format!("TagSpecification.{spec}.ResourceType")) else {
            break;
        };
        let mut tags = Vec::new();
        for n in 1.. {
            let Some(key) = form.get(&format!("TagSpecification.{spec}.Tag.{n}.Key")) else {
                break;
            };
            let value = form
                .get(&format!("TagSpecification.{spec}.Tag.{n}.Value"))
                .cloned()
                .unwrap_or_default();
            tags.push((key.clone(), value));
        }
        assert!(
            out.insert(kind.clone(), tags).is_none(),
            "resource type {kind} is specified twice"
        );
    }
    out
}

/// The deadline tag's fixed form: `YYYY-MM-DDThh:mm:ssZ`.
fn is_fixed_form(value: &str) -> bool {
    let b = value.as_bytes();
    b.len() == 20
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b'T',
            13 | 16 => *c == b':',
            19 => *c == b'Z',
            _ => c.is_ascii_digit(),
        })
}

fn deadline_tag(deadline: DateTime<Utc>) -> String {
    deadline.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// The `ah:deadline` value of every create request the endpoint received
/// from `first` on.
fn create_deadlines(ec2: &Ec2Fake, first: usize) -> Vec<Option<String>> {
    ec2.requests()[first..]
        .iter()
        .filter(|r| CREATE_ACTIONS.contains(&action_of(r).as_str()))
        .flat_map(|r| {
            tag_specifications(&parse_form(&r.body))
                .into_values()
                .map(|tags| tags.into_iter().find(|(k, _)| k == "ah:deadline").map(|(_, v)| v))
                .collect::<Vec<_>>()
        })
        .collect()
}

#[test]
fn aws_adapter_tags_every_created_resource_at_creation() {
    let log = TestLog::new("aws_adapter_tags_every_created_resource_at_creation");
    let world = World::new();
    let shared = world.shared_adapter(AwsLimits::default());
    let requested_at = Utc::now();
    let deadline = requested_at + chrono::Duration::hours(2);
    let launch = shared
        .for_launch(launch_context(LEASE_ID))
        .unwrap()
        .with_deadline(deadline)
        .expect("a two-hour deadline is inside the four-hour cap");

    // The caller's tags: the lease tags, and one under the contract's prefix
    // that the contract's own value must replace.
    let caller_tags: BTreeMap<String, String> = [
        ("ah-lease-id", LEASE_ID),
        ("ah-owner", "deployment-awp2"),
        ("ah:deadline", "2099-01-01T00:00:00Z"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();

    // The enrollment launch, the plain user-data launch, an image of the
    // instance, then the teardown of all of it.
    let vm = launch
        .create_vm_with_idempotency(&opts(), &bootstrap(), &caller_tags, "client-token-awp2-1")
        .expect("the enrollment launch");
    launch
        .create_vm_with_user_data(
            &opts(),
            &UserDataLaunch {
                user_data: "#!/bin/sh\ntrue\n".into(),
                flavor: Some("t3.small".into()),
                terminate_on_guest_shutdown: true,
            },
            &caller_tags,
            "client-token-awp2-2",
        )
        .expect("the user-data launch");
    let image = launch.finalize_as_image(&vm, "ah-awp2-image").expect("the image");
    launch.delete_vm(&vm, true).expect("terminate");
    launch.delete_image(&image).expect("deregister");

    let requests = world.ec2.requests();
    let actions: Vec<String> = requests.iter().map(action_of).collect();
    log.line(format!("ec2 actions: {actions:?}"));

    // Every EC2 call is signed by the launch's one minted session.
    let issued = world.sts.issued();
    assert_eq!(issued.len(), 1, "one session for the launch");
    let session_key = issued[0].access_key_id.clone();
    for signer in world.ec2.signers() {
        assert_eq!(signer.as_deref(), Ok(session_key.as_str()));
    }
    // The run tag is the run the session is narrowed to.
    let policy: serde_json::Value =
        serde_json::from_str(issued[0].form.get("Policy").unwrap()).unwrap();
    assert_eq!(
        policy["Statement"][0]["Condition"]["StringEquals"]["aws:RequestTag/ah:run"],
        LEASE_ID
    );

    let owner = format!("arn:aws:sts::{ACCOUNT}:assumed-role/ah-provisioner/ah-{SESSION_ID}");
    let cap = requested_at + chrono::Duration::from_std(DEFAULT_MAX_DEADLINE).unwrap();
    let mut walked = 0;
    for req in &requests {
        let action = action_of(req);
        if !CREATE_ACTIONS.contains(&action.as_str()) {
            continue;
        }
        walked += 1;
        let form = parse_form(&req.body);
        let specs = tag_specifications(&form);
        log.line(format!("{action}: {specs:?}"));
        let kinds: BTreeSet<&str> = specs.keys().map(String::as_str).collect();
        assert_eq!(
            kinds,
            created_types(&action),
            "{action} tags every resource it creates"
        );
        for (kind, tags) in &specs {
            let keys: Vec<&str> = tags.iter().map(|(k, _)| k.as_str()).collect();
            let unique: BTreeSet<&str> = keys.iter().copied().collect();
            assert_eq!(
                unique.len(),
                keys.len(),
                "{action} {kind}: a key twice: {keys:?}"
            );
            let tag = |key: &str| {
                tags.iter()
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| v.as_str())
                    .unwrap_or_else(|| panic!("{action} {kind} has no {key} tag: {tags:?}"))
            };
            assert_eq!(tag("ah:managed"), "true", "{action} {kind}");
            assert_eq!(tag("ah:run"), LEASE_ID, "{action} {kind}");
            assert_eq!(tag("ah:session"), SESSION_ID, "{action} {kind}");
            assert_eq!(tag("ah:owner"), owner, "{action} {kind}");
            let tagged = tag("ah:deadline");
            assert!(is_fixed_form(tagged), "{action} {kind}: {tagged}");
            assert_eq!(tagged, deadline_tag(deadline), "{action} {kind}");
            let parsed: DateTime<Utc> = tagged.parse().unwrap();
            assert!(parsed <= cap, "{action} {kind}: {tagged} is inside the cap");
        }
    }
    // Vacuity guard: the endpoint's own count of creates is what was walked,
    // and the launch made the three it was asked for.
    assert_eq!(walked, world.create_calls());
    assert_eq!(
        actions.iter().filter(|a| *a == "RunInstances").count(),
        2,
        "{actions:?}"
    );
    assert_eq!(
        actions.iter().filter(|a| *a == "CreateImage").count(),
        1,
        "{actions:?}"
    );
    // Two launches, each with its per-run security group, and the image.
    assert_eq!(walked, 5);
    assert_eq!(
        actions.iter().filter(|a| *a == "CreateSecurityGroup").count(),
        2,
        "{actions:?}"
    );
    // Tags are set in the create calls only, never afterwards.
    assert!(
        !actions.iter().any(|a| a == "CreateTags"),
        "no CreateTags follows a create: {actions:?}"
    );
    // The teardown ran (and created nothing).
    assert!(actions.iter().any(|a| a == "TerminateInstances"));
    assert!(actions.iter().any(|a| a == "DeregisterImage"));

    // Negative control: a deadline over the cap is refused before any call.
    let (ec2_before, sts_before) = (world.ec2.requests().len(), world.sts.issued().len());
    let over = Utc::now()
        + chrono::Duration::from_std(DEFAULT_MAX_DEADLINE).unwrap()
        + chrono::Duration::seconds(60);
    let refused = shared
        .for_launch(launch_context("lease-awp2-jti-0002"))
        .unwrap()
        .with_deadline(over)
        .err()
        .expect("a deadline past the cap is refused");
    log.line(format!("refused: {refused}"));
    assert!(
        refused.to_string().contains("limits.max_deadline"),
        "{refused}"
    );
    assert_eq!(world.ec2.requests().len(), ec2_before, "no EC2 call");
    assert_eq!(world.sts.issued().len(), sts_before, "no STS call");
}

#[test]
fn aws_launch_refuses_a_deadline_beyond_the_cap() {
    let log = TestLog::new("aws_launch_refuses_a_deadline_beyond_the_cap");
    let world = World::new();
    let shared = world.shared_adapter(AwsLimits::default());
    let cap = chrono::Duration::from_std(DEFAULT_MAX_DEADLINE).unwrap();
    // The request time, whole seconds so the tag shows the exact cap.
    let requested_at: DateTime<Utc> = deadline_tag(Utc::now()).parse().unwrap();

    let mut launch_n = 0;
    let mut try_launch = |deadline: DateTime<Utc>, requested_at: DateTime<Utc>| {
        launch_n += 1;
        let ec2_before = world.ec2.requests().len();
        let creates_before = world.create_calls();
        let sts_before = world.sts.issued().len();
        let outcome = shared
            .for_launch(launch_context(&format!("lease-awp2-cap-{launch_n}")))
            .unwrap()
            .with_deadline_requested_at(deadline, requested_at)
            .and_then(|launch| launch.create_vm(&opts()));
        log.line(format!(
            "deadline {deadline} requested at {requested_at}: {outcome:?}"
        ));
        let deadlines = create_deadlines(&world.ec2, ec2_before);
        (
            outcome,
            world.create_calls() - creates_before,
            world.ec2.requests().len() - ec2_before,
            world.sts.issued().len() - sts_before,
            deadlines,
        )
    };

    // One second over the cap: refused, naming the cap, with no call at all.
    let (outcome, creates, ec2_calls, sts_calls, _) = try_launch(
        requested_at + cap + chrono::Duration::seconds(1),
        requested_at,
    );
    let err = outcome.expect_err("one second over the cap is refused");
    let text = err.to_string();
    assert!(text.contains("limits.max_deadline"), "{text}");
    assert!(
        text.contains(&deadline_tag(requested_at + cap)),
        "names the latest deadline allowed: {text}"
    );
    assert_eq!((creates, ec2_calls, sts_calls), (0, 0, 0));

    // Exactly at the cap: proceeds, and its creates carry that deadline.
    let at_cap = requested_at + cap;
    let (outcome, creates, _, _, deadlines) = try_launch(at_cap, requested_at);
    outcome.expect("a deadline exactly at the cap proceeds");
    assert_eq!(
        creates, 2,
        "the proceeding launch made its create calls (its security group and instance)"
    );
    assert!(!deadlines.is_empty());
    assert!(
        deadlines.iter().all(|d| d.as_deref() == Some(deadline_tag(at_cap).as_str())),
        "{deadlines:?}"
    );

    // Negative control: one second inside the cap is not refused.
    let (outcome, creates, _, _, _) =
        try_launch(at_cap - chrono::Duration::seconds(1), requested_at);
    outcome.expect("one second inside the cap proceeds");
    assert_eq!(creates, 2);

    // The cap counts from the request, not from when the adapter was built:
    // a deadline over the cap of the adapter's construction time but inside
    // the cap of a later request is accepted.
    let later = requested_at + chrono::Duration::minutes(30);
    let (outcome, creates, _, _, _) = try_launch(later + cap, later);
    outcome.expect("the cap is counted from the request");
    assert_eq!(creates, 2);

    // The production entry point counts from now.
    let refused = shared
        .for_launch(launch_context("lease-awp2-cap-now"))
        .unwrap()
        .with_deadline(Utc::now() + cap + chrono::Duration::seconds(60));
    assert!(refused.is_err(), "over the cap from now is refused");

    // A configured `limits.max_deadline` replaces the default.
    let tight = world.shared_adapter(AwsLimits {
        max_deadline: Duration::from_secs(30 * 60),
        ..AwsLimits::default()
    });
    let ec2_before = world.ec2.requests().len();
    let err = tight
        .for_launch(launch_context("lease-awp2-cap-tight"))
        .unwrap()
        .with_deadline_requested_at(requested_at + chrono::Duration::hours(1), requested_at)
        .err()
        .expect("an hour is over a thirty-minute cap");
    assert!(err.to_string().contains("limits.max_deadline"), "{err}");
    assert_eq!(world.ec2.requests().len(), ec2_before);
}

/// Captures the `tracing` events a closure emits, as text.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
    type Writer = Capture;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Run `f` and return its result with the log it wrote.
fn with_log<T>(f: impl FnOnce() -> T) -> (T, String) {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .with_writer(capture.clone())
        .finish();
    let out = tracing::subscriber::with_default(subscriber, f);
    let text = String::from_utf8_lossy(&capture.0.lock().unwrap()).to_string();
    (out, text)
}

/// The log line that names the default deadline.
const DEFAULT_LOG: &str = "requested no deadline";

#[test]
fn aws_launch_without_a_deadline_takes_the_cap_as_its_deadline() {
    let log = TestLog::new("aws_launch_without_a_deadline_takes_the_cap_as_its_deadline");
    let world = World::new();

    // One launch with no deadline under `limits` (a cap of `max`), observed
    // between the request time bounds `before` and `after`.
    let launch_without_deadline = |limits: AwsLimits, lease: &str| {
        let max = chrono::Duration::from_std(limits.max_deadline).unwrap();
        let shared = world.shared_adapter(limits);
        let ec2_before = world.ec2.requests().len();
        let creates_before = world.create_calls();
        let before = Utc::now();
        let (vm, text) = with_log(|| {
            let launch = shared.for_launch(launch_context(lease)).unwrap();
            let vm = launch.create_vm(&opts()).expect("the launch proceeds");
            launch.finalize_as_image(&vm, "ah-awp2-default").expect("the image");
            vm
        });
        let after = Utc::now();
        log.line(format!("{lease}: {vm}; log:\n{text}"));
        let deadlines = create_deadlines(&world.ec2, ec2_before);
        // Vacuity guard: the endpoint recorded the launch's three creates,
        // and every resource type of them was walked.
        assert_eq!(world.create_calls() - creates_before, 3);
        assert_eq!(
            deadlines.len(),
            6,
            "security group, instance, volume, interface, image, snapshot"
        );
        let tag = deadlines[0].clone().expect("the create carries ah:deadline");
        assert!(
            deadlines.iter().all(|d| d.as_deref() == Some(tag.as_str())),
            "every resource carries the same deadline: {deadlines:?}"
        );
        // The request time plus the cap, within the window the request ran
        // in (the tag drops sub-seconds, so the lower bound is floored).
        let tagged: DateTime<Utc> = tag.parse().unwrap();
        let low: DateTime<Utc> = deadline_tag(before + max).parse().unwrap();
        assert!(
            low <= tagged && tagged <= after + max,
            "{tag} is the request time plus the cap ({low} ..= {})",
            after + max
        );
        // The launch log names the default and its value.
        assert!(
            text.contains(DEFAULT_LOG),
            "the log names the default: {text}"
        );
        assert!(text.contains("limits.max_deadline"), "{text}");
        assert!(
            text.contains(&tag),
            "the log names the deadline {tag}: {text}"
        );
        tagged - before
    };

    let default_span = launch_without_deadline(AwsLimits::default(), "lease-awp2-default-1");
    let default_cap = chrono::Duration::from_std(DEFAULT_MAX_DEADLINE).unwrap();
    assert!(
        (default_span - default_cap).num_seconds().abs() <= 60,
        "{default_span}"
    );
    // Vacuity guard: a configured cap moves the default with it.
    let tight_span = launch_without_deadline(
        AwsLimits {
            max_deadline: Duration::from_secs(30 * 60),
            ..AwsLimits::default()
        },
        "lease-awp2-default-2",
    );
    assert!(
        (tight_span - chrono::Duration::minutes(30)).num_seconds().abs() <= 60,
        "{tight_span}"
    );

    // Negative control: a requested deadline is used as it is, and the log
    // names no default.
    let shared = world.shared_adapter(AwsLimits::default());
    let ec2_before = world.ec2.requests().len();
    let wanted = Utc::now() + chrono::Duration::minutes(45);
    let (_, text) = with_log(|| {
        shared
            .for_launch(launch_context("lease-awp2-default-3"))
            .unwrap()
            .with_deadline(wanted)
            .unwrap()
            .create_vm(&opts())
            .expect("the launch proceeds")
    });
    let deadlines = create_deadlines(&world.ec2, ec2_before);
    assert_eq!(
        deadlines.len(),
        4,
        "security group, instance, volume, interface"
    );
    assert!(
        deadlines.iter().all(|d| d.as_deref() == Some(deadline_tag(wanted).as_str())),
        "{deadlines:?}"
    );
    assert!(!text.contains(DEFAULT_LOG), "no default is named: {text}");
}
