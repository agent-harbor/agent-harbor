// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AWP3: `ah cloud aws audit` and `ah cloud aws reap` as library calls
//! (`specs/Cloud-VM-AWS-Account-Contract.md`, AWC-AREQ5 "Audit", AWC-AREQ7
//! and "Audit and reap"; `specs/CLI/cloud-aws.md`;
//! `milestones/2026-11-25-AWS-Provisioning-Contract.milestones.org`).
//!
//! Mocks (`allowed_mocks`): the recording STS and EC2 endpoints
//! (`support::aws_fakes`), which verify every signature and keep an
//! inventory with creation times, apply the describe calls' tag filters, and
//! refuse deletes as EC2 does (a security group or volume an instance still
//! uses, a snapshot a registered image is backed by). AWS has no local mode,
//! and a real account costs money. The adapter, the minted sessions, the
//! launches, the ledger, the audit and the reaper are the production code.
//!
//! - `aws_audit_and_reap_find_and_remove_expired_resources` (the milestone's
//!   verification): one run launched with a deadline two hours past (its
//!   instance, volume, interface and security group, and an image with its
//!   snapshot), one live run, and resources no `ah:managed` tag marks. The
//!   audit lists both runs and marks the expired one's resources expired;
//!   `reap --all-expired` deletes exactly the expired run's resources, every
//!   kind (volume, interface, snapshot and image included), in dependency
//!   order, each through a session narrowed to that run, and closes them in
//!   its ledger with the layer `reap`. Vacuity guard: the endpoint holds
//!   every expired resource before and none after. Negative control: the
//!   unmanaged resources (one carrying the expired run's tag and deadline)
//!   and the live run survive, and no request names them.
//! - `aws_reap_run_removes_a_leaked_security_group_whatever_its_deadline`
//!   (the manager's AWP2-time requirement): a run whose teardown could not
//!   delete its security group leaves it open in the ledger; the audit lists
//!   it, `reap --run` deletes it although its deadline is hours away, and
//!   closes it in the ledger. Negative control: another live run is not
//!   touched.
//!
//! - `aws_reap_scope_never_reaches_outside_its_selection` (the manager's
//!   decision of 2026-12-05): one run's resources around every boundary of
//!   the selection. `--all-expired` deletes only the `ah:managed` one past
//!   its deadline plus the grace; it leaves the one with no `ah:managed`,
//!   the managed ones not yet expired (a later deadline tag; within the
//!   grace; no deadline tag and a recent creation time) and the one with
//!   neither deadline nor creation time. Another region's resource is never
//!   described (no request is signed for its region) and another account's
//!   public image and snapshot are never listed. `--run` is the one path
//!   that ignores the deadline: it deletes the run's not-yet-expired
//!   resources, after telling its plan callback, which sees them still in
//!   the account, what it will delete with each one's expiry; it too leaves
//!   the other region, the other account and the unmanaged resource alone.
//!
//! Falsifying mutations (recorded in the milestone): matching on the run tag
//! only (dropping `ah:managed` from `aws_audit::selector`) deletes the
//! unmanaged volume and turns the negative control red; choosing every
//! resource for `--all-expired` (dropping its expiry check in
//! `AwsEc2Orchestrator::reap_with_plan`) deletes the not-yet-expired volumes
//! and turns the scope test red.

#![cfg(unix)]

#[path = "support/contract_world.rs"]
mod contract_world;
mod support;

use std::collections::BTreeSet;
use std::time::Duration;

use ah_cloud_vm::aws::{AwsEc2Orchestrator, AwsLaunchOptions};
use ah_cloud_vm::aws_audit::AuditedResource;
use ah_cloud_vm::aws_audit::{
    AuditPolicy, DEFAULT_GRACE, Expiry, LedgerState, ReapOptions, ReapResult, ReapScope,
};
use ah_cloud_vm::aws_ledger::{LedgerEvent, RunLedger};
use ah_cloud_vm::aws_tags::AwsLimits;
use ah_cloud_vm::aws_teardown::TeardownPolicy;
use ah_vm::VmOrchestrator;
use chrono::{DateTime, Utc};
use contract_world::{World, context, deadline_tag, ingress, opts};
use support::{TestLog, action_of, parse_form};

const EXPIRED: &str = "lease-awp3-expired";
const LIVE: &str = "lease-awp3-live";

/// Fast waits: the fake terminates at once.
const OPTIONS: ReapOptions = ReapOptions {
    termination_wait: Duration::from_secs(5),
    poll: Duration::from_millis(10),
};

const DELETES: &[&str] = &[
    "TerminateInstances",
    "DisassociateAddress",
    "ReleaseAddress",
    "DeregisterImage",
    "DeleteSnapshot",
    "DeleteVolume",
    "DeleteNetworkInterface",
    "DeleteSecurityGroup",
    "DeleteKeyPair",
];

fn shared(world: &World) -> AwsEc2Orchestrator {
    world.shared(
        "us-east-1",
        AwsLimits::default(),
        ingress(),
        AwsLaunchOptions::default(),
    )
}

/// A launch of `run` whose deadline is `deadline` (`None`: the default, the
/// request time plus `limits.max_deadline`).
fn launch(
    world: &World,
    run: &str,
    deadline: Option<DateTime<Utc>>,
) -> (AwsEc2Orchestrator, String) {
    let mut adapter = shared(world).for_launch(context(run)).unwrap();
    if let Some(deadline) = deadline {
        adapter = adapter.with_deadline_requested_at(deadline, Utc::now()).unwrap();
    }
    let vm = adapter.create_vm(&opts()).expect("the launch");
    (adapter, vm)
}

/// Every managed `(kind, id)` the endpoint holds for `run` (an instance:
/// not terminated).
fn held(world: &World, run: &str) -> BTreeSet<(String, String)> {
    world.ec2.with_inventory(|inv| {
        inv.resources
            .iter()
            .filter(|r| r.tags.get("ah:run").map(String::as_str) == Some(run))
            .filter(|r| r.tags.get("ah:managed").map(String::as_str) == Some("true"))
            .filter(|r| r.state != "terminated")
            .map(|r| (r.kind.clone(), r.id.clone()))
            .collect()
    })
}

fn managed_tags<'a>(run: &'a str, deadline: &'a str) -> Vec<(&'a str, &'a str)> {
    vec![
        ("ah:managed", "true"),
        ("ah:run", run),
        ("ah:session", "sess-awp3"),
        ("ah:deadline", deadline),
    ]
}

/// The index of the first and last request of `action` from `from` on.
fn positions(world: &World, from: usize, action: &str) -> Vec<usize> {
    world.ec2.requests()[from..]
        .iter()
        .enumerate()
        .filter(|(_, r)| action_of(r) == action)
        .map(|(i, _)| i)
        .collect()
}

/// The run each delete request from `from` on was narrowed to: the session
/// policy of the STS session whose key signed it names exactly one run.
fn delete_signers(world: &World, from: usize) -> Vec<(String, String)> {
    let requests = world.ec2.requests();
    let signers = world.ec2.signers();
    assert_eq!(requests.len(), signers.len());
    let issued = world.sts.issued();
    let mut out = Vec::new();
    for (request, signer) in requests[from..].iter().zip(&signers[from..]) {
        let action = action_of(request);
        if !DELETES.contains(&action.as_str()) {
            continue;
        }
        let key = signer.clone().expect("a verified signature");
        let session = issued
            .iter()
            .find(|s| s.access_key_id == key)
            .unwrap_or_else(|| panic!("{action} was signed by {key}, which is no STS session"));
        let policy = session.form.get("Policy").cloned().unwrap_or_default();
        let runs: Vec<&str> = [EXPIRED, LIVE, "lease-awp3-leak", "lease-awp3-other"]
            .into_iter()
            .filter(|run| policy.contains(&format!("\"{run}\"")))
            .collect();
        assert_eq!(runs.len(), 1, "{action}: {policy}");
        out.push((action, runs[0].to_string()));
    }
    out
}

#[test]
fn aws_audit_and_reap_find_and_remove_expired_resources() {
    let log = TestLog::new("aws_audit_and_reap_find_and_remove_expired_resources");
    let world = World::new();
    // The expired run's root volume outlives its instance (as a volume made
    // without `DeleteOnTermination`, or detached), so the reaper must delete
    // it itself.
    world.ec2.with_inventory(|inv| inv.keep_volumes_after_termination = true);
    let past = Utc::now() - chrono::Duration::hours(2);
    let past_tag = deadline_tag(past);
    let (expired, vm) = launch(&world, EXPIRED, Some(past));
    let image = expired.finalize_as_image(&vm, "awp3-expired-image").expect("CreateImage");
    let (_live, _live_vm) = launch(&world, LIVE, None);

    // What a run's launches do not make, seeded with the run's tags: a
    // detached interface, an address and a key pair.
    let tags = managed_tags(EXPIRED, &past_tag);
    world
        .ec2
        .seed_resource("network-interface", "eni-0awp3detached", &tags, "", &[]);
    world.ec2.seed_resource("address", "eipalloc-0awp3", &tags, "", &[]);
    world.ec2.seed_resource(
        "key-pair",
        "key-0awp3",
        &tags,
        "2026-12-01T00:00:00.000Z",
        &["awp3-key"],
    );
    // Managed, but not reapable by `--all-expired`: a volume within the
    // grace, and a group with no deadline and no creation time.
    let grace_tag = deadline_tag(Utc::now() - chrono::Duration::minutes(1));
    world.ec2.seed_resource(
        "volume",
        "vol-0awp3grace",
        &managed_tags(EXPIRED, &grace_tag),
        "",
        &[],
    );
    world.ec2.seed_resource(
        "security-group",
        "sg-0awp3nodeadline",
        &[("ah:managed", "true"), ("ah:run", EXPIRED)],
        "",
        &["ah-awp3-nodeadline"],
    );
    // Negative control: not `ah:managed`, though one carries the expired
    // run's tag and deadline.
    world.ec2.seed_resource(
        "volume",
        "vol-0awp3unmanaged",
        &[("ah:run", EXPIRED), ("ah:deadline", &past_tag)],
        "2026-12-01T00:00:00.000Z",
        &[],
    );
    world.ec2.seed_resource(
        "security-group",
        "sg-0awp3untagged",
        &[],
        "",
        &["default-ish"],
    );

    let survivors: BTreeSet<(String, String)> = [
        ("volume", "vol-0awp3grace"),
        ("security-group", "sg-0awp3nodeadline"),
    ]
    .into_iter()
    .map(|(k, i)| (k.to_string(), i.to_string()))
    .collect();
    let expired_before: BTreeSet<(String, String)> =
        held(&world, EXPIRED).difference(&survivors).cloned().collect();
    let live_before = held(&world, LIVE);
    log.line(format!(
        "expired run: {expired_before:?}\nlive run: {live_before:?}"
    ));
    // Vacuity guard: every kind of the expired run is present before.
    let kinds: BTreeSet<&str> = expired_before.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        kinds,
        BTreeSet::from([
            "instance",
            "address",
            "image",
            "snapshot",
            "volume",
            "network-interface",
            "security-group",
            "key-pair"
        ]),
        "{expired_before:?}"
    );
    assert!(expired_before.contains(&("image".to_string(), image.clone())));
    assert_eq!(live_before.len(), 4, "{live_before:?}");

    let base = shared(&world);
    let policy = AuditPolicy::for_adapter(&base, DEFAULT_GRACE);

    // The audit lists both runs and marks the expired.
    let audit = base.audit(&policy, Utc::now());
    log.line(format!(
        "audit: {}",
        serde_json::to_string_pretty(&audit).unwrap()
    ));
    assert!(audit.complete(), "{:?}", audit.errors);
    // Negative control, first: an unmanaged resource is never listed.
    assert!(
        !audit
            .resources
            .iter()
            .any(|r| r.id.contains("unmanaged") || r.id.contains("untagged")),
        "an unmanaged resource is never listed"
    );
    let listed = |run: &str, expiry: Expiry| -> BTreeSet<(String, String)> {
        audit
            .resources
            .iter()
            .filter(|r| r.run.as_deref() == Some(run) && r.expiry == expiry)
            .map(|r| (r.kind.clone(), r.id.clone()))
            .collect()
    };
    assert_eq!(listed(EXPIRED, Expiry::Expired), expired_before);
    assert_eq!(listed(LIVE, Expiry::Live), live_before);
    assert_eq!(
        listed(EXPIRED, Expiry::WithinGrace),
        BTreeSet::from([("volume".to_string(), "vol-0awp3grace".to_string())])
    );
    assert_eq!(
        listed(EXPIRED, Expiry::Unreapable),
        BTreeSet::from([(
            "security-group".to_string(),
            "sg-0awp3nodeadline".to_string()
        )])
    );
    assert_eq!(audit.expired, expired_before.len());
    // The ledger: both runs' launches are open and still in the account; the
    // image's snapshot is in no ledger.
    for run in [EXPIRED, LIVE] {
        let entry = audit.ledgers.iter().find(|l| l.run == run).expect("the run's ledger");
        assert!(!entry.open.is_empty());
        assert!(
            entry.open.iter().all(|e| e.exists == Some(true)),
            "{entry:?}"
        );
    }
    let state_of = |kind: &str| {
        audit
            .resources
            .iter()
            .find(|r| r.run.as_deref() == Some(EXPIRED) && r.kind == kind)
            .unwrap()
            .ledger
    };
    assert_eq!(state_of("instance"), Some(LedgerState::Open));
    assert_eq!(state_of("image"), Some(LedgerState::Open));
    assert_eq!(state_of("snapshot"), None);

    // `reap --all-expired`.
    let from = world.ec2.requests().len();
    let report = base.reap(&policy, &ReapScope::AllExpired, &OPTIONS, Utc::now());
    log.line(format!(
        "reap: {}",
        serde_json::to_string_pretty(&report).unwrap()
    ));
    assert!(report.succeeded(), "{report:?}");
    assert!(report.deferred.is_empty(), "{:?}", report.deferred);
    let removed: BTreeSet<(String, String)> = report
        .deleted
        .iter()
        .chain(&report.gone)
        .map(|o| (o.kind.clone(), o.id.clone()))
        .collect();
    assert_eq!(removed, expired_before);
    for kind in ["volume", "network-interface", "snapshot", "image"] {
        assert!(
            report.deleted.iter().any(|o| o.kind == kind && o.result == ReapResult::Deleted),
            "{kind} deleted: {report:?}"
        );
    }
    assert!(report.deleted.iter().chain(&report.gone).all(|o| o.run == EXPIRED));
    assert_eq!(
        report.kept.len(),
        live_before.len() + 1,
        "{:?}",
        report.kept
    );
    assert_eq!(report.unreapable.len(), 1, "{:?}", report.unreapable);

    // Vacuity guard: absent after.
    assert!(
        held(&world, EXPIRED).difference(&survivors).next().is_none(),
        "{:?}",
        held(&world, EXPIRED)
    );
    for (kind, id) in &survivors {
        assert!(world.ec2.holds(kind, id), "{kind} {id} survives");
    }
    // Negative control: the unmanaged resources and the live run survive,
    // and no request named the unmanaged ones.
    assert!(world.ec2.holds("volume", "vol-0awp3unmanaged"));
    assert!(world.ec2.holds("security-group", "sg-0awp3untagged"));
    assert_eq!(held(&world, LIVE), live_before);
    for request in &world.ec2.requests()[from..] {
        let form = parse_form(&request.body);
        assert!(
            !form.values().any(|v| v.contains("unmanaged") || v.contains("untagged")),
            "{form:?}"
        );
    }

    // Dependency order: instances first, images before their snapshots.
    let first = |action: &str| *positions(&world, from, action).first().unwrap();
    let last = |action: &str| *positions(&world, from, action).last().unwrap();
    for dependent in [
        "DeleteVolume",
        "DeleteNetworkInterface",
        "DeleteSecurityGroup",
        "DeregisterImage",
    ] {
        assert!(last("TerminateInstances") < first(dependent), "{dependent}");
    }
    assert!(last("DeregisterImage") < first("DeleteSnapshot"));
    // Each delete went through a session narrowed to the expired run.
    let signed = delete_signers(&world, from);
    assert!(!signed.is_empty());
    assert!(signed.iter().all(|(_, run)| run == EXPIRED), "{signed:?}");

    // The run's ledger closed what it held, as removed by the reaper.
    let ledger = RunLedger::new(world.ledger_dir.path(), EXPIRED).read().unwrap();
    assert!(ledger.open().is_empty(), "{ledger:#?}");
    for (kind, id) in [("instance", vm.as_str()), ("image", image.as_str())] {
        assert!(
            ledger
                .closed()
                .any(|r| r.kind == kind && r.id == id && r.layer.as_deref() == Some("reap")),
            "{kind} {id}: {ledger:#?}"
        );
    }
    assert!(
        ledger
            .closed()
            .any(|r| r.kind == "security-group" && r.layer.as_deref() == Some("reap"))
    );

    // A second audit finds nothing expired and the live run as it was.
    let again = base.audit(&policy, Utc::now());
    assert_eq!(again.expired, 0, "{:?}", again.resources);
    assert_eq!(listed_after(&again, LIVE), live_before);
}

fn listed_after(
    audit: &ah_cloud_vm::aws_audit::AuditReport,
    run: &str,
) -> BTreeSet<(String, String)> {
    audit
        .resources
        .iter()
        .filter(|r| r.run.as_deref() == Some(run))
        .map(|r| (r.kind.clone(), r.id.clone()))
        .collect()
}

#[test]
fn aws_reap_run_removes_a_leaked_security_group_whatever_its_deadline() {
    let log = TestLog::new("aws_reap_run_removes_a_leaked_security_group_whatever_its_deadline");
    let world = World::new();
    let (_other, _) = launch(&world, "lease-awp3-other", None);
    let other_before = held(&world, "lease-awp3-other");

    // The teardown cannot delete the group: it stays open in the ledger.
    world.ec2.with_inventory(|inv| inv.refuse_security_group_deletes = true);
    let (run, vm) = launch(&world, "lease-awp3-leak", None);
    run.delete_vm(&vm, true).expect("terminate");
    let teardown = run
        .verify_run_teardown(&TeardownPolicy {
            attempts: 2,
            first_backoff: Duration::from_millis(10),
            max_backoff: Duration::from_millis(10),
        })
        .unwrap();
    assert!(!teardown.verified);
    let group = teardown.remaining[0].id.clone();
    assert_eq!(teardown.remaining[0].kind, "security-group");
    world.ec2.with_inventory(|inv| inv.refuse_security_group_deletes = false);

    let base = shared(&world);
    let policy = AuditPolicy::for_adapter(&base, DEFAULT_GRACE);
    let audit = base.audit(&policy, Utc::now());
    let listed = audit
        .resources
        .iter()
        .find(|r| r.id == group)
        .expect("the audit lists the leaked group");
    assert_eq!(listed.expiry, Expiry::Live, "its deadline is hours away");
    assert_eq!(listed.ledger, Some(LedgerState::Open));
    // `--all-expired` leaves it: it is not due.
    let report = base.reap(&policy, &ReapScope::AllExpired, &OPTIONS, Utc::now());
    assert!(report.deleted.is_empty(), "{report:?}");
    assert!(world.ec2.holds("security-group", &group));

    let from = world.ec2.requests().len();
    let report = base.reap(
        &policy,
        &ReapScope::Run("lease-awp3-leak".into()),
        &OPTIONS,
        Utc::now(),
    );
    log.line(format!(
        "reap --run: {}",
        serde_json::to_string_pretty(&report).unwrap()
    ));
    assert!(report.succeeded(), "{report:?}");
    assert_eq!(report.deleted.len(), 1, "{report:?}");
    assert_eq!(report.deleted[0].id, group);
    assert_eq!(report.deleted[0].expiry, Expiry::Live);
    assert_eq!(report.deleted[0].ledger, Some(LedgerEvent::Closed));
    assert!(!world.ec2.holds("security-group", &group));
    let ledger = RunLedger::new(world.ledger_dir.path(), "lease-awp3-leak").read().unwrap();
    assert!(ledger.open().is_empty(), "{ledger:#?}");
    assert!(ledger.closed().any(|r| r.id == group && r.layer.as_deref() == Some("reap")));
    // Every describe of the reap named the run; the delete went through its
    // session. Negative control: the other run is untouched.
    for request in &world.ec2.requests()[from..] {
        let form = parse_form(&request.body);
        if form["Action"].starts_with("Describe") {
            assert_eq!(
                form.get("Filter.2.Value.1").map(String::as_str),
                Some("lease-awp3-leak"),
                "{form:?}"
            );
        }
    }
    assert_eq!(
        delete_signers(&world, from),
        [(
            "DeleteSecurityGroup".to_string(),
            "lease-awp3-leak".to_string()
        )]
    );
    assert_eq!(held(&world, "lease-awp3-other"), other_before);
}

/// The region in a request's SigV4 credential scope.
fn signed_region(request: &ah_cloud_vm::mock_http::CapturedRequest) -> String {
    request
        .headers
        .get("authorization")
        .and_then(|auth| auth.split("Credential=").nth(1))
        .and_then(|credential| credential.split('/').nth(2))
        .unwrap_or_default()
        .to_string()
}

#[test]
fn aws_reap_scope_never_reaches_outside_its_selection() {
    const RUN: &str = "lease-awp3-scope";
    const FOREIGN_ACCOUNT: &str = "210987654321";
    let log = TestLog::new("aws_reap_scope_never_reaches_outside_its_selection");
    let world = World::new();
    let now = Utc::now();
    let past = deadline_tag(now - chrono::Duration::hours(2));
    let future = deadline_tag(now + chrono::Duration::hours(2));
    let in_grace = deadline_tag(now - chrono::Duration::minutes(1));
    let recent = (now - chrono::Duration::hours(1)).format("%Y-%m-%dT%H:%M:%S.000Z").to_string();
    let managed = |deadline: &'static str| -> Vec<(&'static str, String)> {
        let mut tags = vec![
            ("ah:managed", "true".to_string()),
            ("ah:run", RUN.to_string()),
        ];
        let value = match deadline {
            "past" => Some(past.clone()),
            "future" => Some(future.clone()),
            "grace" => Some(in_grace.clone()),
            _ => None,
        };
        if let Some(value) = value {
            tags.push(("ah:deadline", value));
        }
        tags
    };
    let seed = |region: &str,
                owner: &str,
                kind: &str,
                id: &str,
                tags: &[(&str, String)],
                created: &str| {
        let tags: Vec<(&str, &str)> = tags.iter().map(|(k, v)| (*k, v.as_str())).collect();
        world.ec2.seed_resource_at(region, owner, kind, id, &tags, created, &[]);
    };
    // In the allowed region, the caller's account.
    seed(
        "us-east-1",
        "",
        "volume",
        "vol-0scopedue",
        &managed("past"),
        "",
    );
    seed(
        "us-east-1",
        "",
        "volume",
        "vol-0scopenotyet",
        &managed("future"),
        "",
    );
    seed(
        "us-east-1",
        "",
        "volume",
        "vol-0scopeingrace",
        &managed("grace"),
        "",
    );
    seed(
        "us-east-1",
        "",
        "volume",
        "vol-0scopefresh",
        &managed("none"),
        &recent,
    );
    seed(
        "us-east-1",
        "",
        "volume",
        "vol-0scopenodeadline",
        &managed("none"),
        "",
    );
    seed(
        "us-east-1",
        "",
        "volume",
        "vol-0scopenomanaged",
        &[("ah:run", RUN.to_string()), ("ah:deadline", past.clone())],
        "",
    );
    // Expired and managed, but in another region or another account.
    seed(
        "eu-west-1",
        "",
        "volume",
        "vol-0scopeeu",
        &managed("past"),
        "",
    );
    seed(
        "eu-west-1",
        "",
        "security-group",
        "sg-0scopeeu",
        &managed("past"),
        "",
    );
    seed(
        "us-east-1",
        FOREIGN_ACCOUNT,
        "image",
        "ami-0scopeforeign",
        &managed("past"),
        "",
    );
    seed(
        "us-east-1",
        FOREIGN_ACCOUNT,
        "snapshot",
        "snap-0scopeforeign",
        &managed("past"),
        "",
    );
    seed(
        "us-east-1",
        FOREIGN_ACCOUNT,
        "volume",
        "vol-0scopeforeign",
        &managed("past"),
        "",
    );
    let outside = [
        ("volume", "vol-0scopenomanaged"),
        ("volume", "vol-0scopeeu"),
        ("security-group", "sg-0scopeeu"),
        ("image", "ami-0scopeforeign"),
        ("snapshot", "snap-0scopeforeign"),
        ("volume", "vol-0scopeforeign"),
    ];
    let named_outside = |from: usize| -> Vec<String> {
        world.ec2.requests()[from..]
            .iter()
            .map(|r| parse_form(&r.body))
            .filter(|form| form.values().any(|v| outside.iter().any(|(_, id)| v == id)))
            .map(|form| format!("{form:?}"))
            .collect()
    };
    let regions_signed = |from: usize| -> BTreeSet<String> {
        world.ec2.requests()[from..].iter().map(signed_region).collect()
    };

    let base = shared(&world);
    let policy = AuditPolicy::for_adapter(&base, DEFAULT_GRACE);
    assert_eq!(policy.regions, ["us-east-1"], "the allowed regions");

    // The audit: what is in scope, each with its expiry.
    let from = world.ec2.requests().len();
    let audit = base.audit(&policy, now);
    log.line(format!(
        "audit: {}",
        serde_json::to_string_pretty(&audit).unwrap()
    ));
    assert!(audit.complete(), "{:?}", audit.errors);
    let expiries: Vec<(String, Expiry)> =
        audit.resources.iter().map(|r| (r.id.clone(), r.expiry)).collect();
    assert_eq!(
        expiries,
        [
            ("vol-0scopedue".to_string(), Expiry::Expired),
            ("vol-0scopefresh".to_string(), Expiry::Live),
            ("vol-0scopeingrace".to_string(), Expiry::WithinGrace),
            ("vol-0scopenodeadline".to_string(), Expiry::Unreapable),
            ("vol-0scopenotyet".to_string(), Expiry::Live),
        ],
        "only the managed resources of the allowed region and the account"
    );
    assert_eq!(
        regions_signed(from),
        BTreeSet::from(["us-east-1".to_string()])
    );
    // The image and snapshot describes asked for the account's own only.
    for request in &world.ec2.requests()[from..] {
        let form = parse_form(&request.body);
        if matches!(
            form["Action"].as_str(),
            "DescribeImages" | "DescribeSnapshots"
        ) {
            assert_eq!(
                form.get("Owner.1").map(String::as_str),
                Some("self"),
                "{form:?}"
            );
        }
    }

    // `--all-expired`: only the expired one.
    let from = world.ec2.requests().len();
    let report = base.reap(&policy, &ReapScope::AllExpired, &OPTIONS, now);
    log.line(format!(
        "reap --all-expired: {}",
        serde_json::to_string_pretty(&report).unwrap()
    ));
    assert!(report.succeeded(), "{report:?}");
    let ids = |list: &[ah_cloud_vm::aws_audit::ReapOutcome]| -> Vec<String> {
        list.iter().map(|o| o.id.clone()).collect()
    };
    assert_eq!(ids(&report.deleted), ["vol-0scopedue"]);
    assert_eq!(report.deleted[0].expiry, Expiry::Expired);
    assert!(
        report.gone.is_empty() && report.deferred.is_empty(),
        "{report:?}"
    );
    let kept: Vec<&str> = report.kept.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(
        kept,
        ["vol-0scopefresh", "vol-0scopeingrace", "vol-0scopenotyet"]
    );
    let unreapable: Vec<&str> = report.unreapable.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(unreapable, ["vol-0scopenodeadline"]);
    assert!(!world.ec2.holds("volume", "vol-0scopedue"));
    for id in [
        "vol-0scopenotyet",
        "vol-0scopeingrace",
        "vol-0scopefresh",
        "vol-0scopenodeadline",
    ] {
        assert!(world.ec2.holds("volume", id), "--all-expired left {id}");
    }
    let deletes: Vec<String> = world.ec2.requests()[from..]
        .iter()
        .map(action_of)
        .filter(|a| DELETES.contains(&a.as_str()))
        .collect();
    assert_eq!(deletes, ["DeleteVolume"], "one delete only");
    assert_eq!(
        regions_signed(from),
        BTreeSet::from(["us-east-1".to_string()])
    );
    assert!(named_outside(from).is_empty(), "{:?}", named_outside(from));

    // `--run`: the run's managed resources whatever their deadline, the plan
    // told first, while they are still in the account.
    let from = world.ec2.requests().len();
    let mut plans: Vec<(String, Vec<AuditedResource>, Vec<bool>)> = Vec::new();
    let report = base.reap_with_plan(
        &policy,
        &ReapScope::Run(RUN.to_string()),
        &OPTIONS,
        now,
        &mut |region, planned| {
            let held = planned.iter().map(|r| world.ec2.holds(&r.kind, &r.id)).collect();
            plans.push((region.to_string(), planned.to_vec(), held));
        },
    );
    log.line(format!(
        "reap --run: {}",
        serde_json::to_string_pretty(&report).unwrap()
    ));
    assert!(report.succeeded(), "{report:?}");
    let mut deleted = ids(&report.deleted);
    deleted.sort();
    assert_eq!(
        deleted,
        [
            "vol-0scopefresh",
            "vol-0scopeingrace",
            "vol-0scopenodeadline",
            "vol-0scopenotyet"
        ]
    );
    assert_eq!(plans.len(), 1, "one region with something to delete");
    let (region, planned, held) = &plans[0];
    assert_eq!(region, "us-east-1");
    let mut planned_ids: Vec<String> = planned.iter().map(|r| r.id.clone()).collect();
    planned_ids.sort();
    assert_eq!(planned_ids, deleted, "the plan names what is deleted");
    assert!(held.iter().all(|h| *h), "the plan comes before the deletes");
    // Each outcome carries its expiry and effective deadline.
    let notyet = report.deleted.iter().find(|o| o.id == "vol-0scopenotyet").unwrap();
    assert_eq!(notyet.expiry, Expiry::Live);
    assert_eq!(notyet.effective_deadline.as_deref(), Some(future.as_str()));
    let planned_notyet = planned.iter().find(|r| r.id == "vol-0scopenotyet").unwrap();
    assert_eq!(planned_notyet.expiry, Expiry::Live);
    assert_eq!(
        planned_notyet.effective_deadline.as_deref(),
        Some(future.as_str())
    );
    assert_eq!(
        report.deleted.iter().find(|o| o.id == "vol-0scopeingrace").unwrap().expiry,
        Expiry::WithinGrace
    );
    assert_eq!(
        regions_signed(from),
        BTreeSet::from(["us-east-1".to_string()])
    );
    assert!(named_outside(from).is_empty(), "{:?}", named_outside(from));
    // Negative control: what is outside the selection is still there.
    world.ec2.with_inventory(|inv| {
        for (kind, id) in outside {
            assert!(
                inv.resources.iter().any(|r| r.kind == kind && r.id == id),
                "{kind} {id} survives"
            );
        }
    });
}
