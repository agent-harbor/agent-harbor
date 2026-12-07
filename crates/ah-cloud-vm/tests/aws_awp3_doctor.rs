// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AWP3: `ah cloud aws doctor` and its launch gate
//! (`specs/Cloud-VM-AWS-Account-Contract.md` AWC-AREQ6 and "The doctor";
//! `milestones/2026-11-25-AWS-Provisioning-Contract.milestones.org`, AWP3).
//!
//! Mocks (`allowed_mocks`): AWS has no local mode, and this campaign touches
//! no account before the proof run (AWC-AREQ10). The adapter's STS and EC2
//! are the AWP1/AWP2 recording endpoints (`support::aws_fakes`); the
//! operator's reads (IAM's `GetRole` and policy simulator, Lambda,
//! EventBridge, Budgets, Service Quotas) are the recording account of
//! `support::aws_doctor_fake`. Its `allowed` and `implicitDeny` simulator
//! answers follow the API reference's sample responses
//! (<https://docs.aws.amazon.com/IAM/latest/APIReference/API_SimulatePrincipalPolicy.html>);
//! its `explicitDeny` answer is constructed, because the reference has no
//! sample of it, from the documented `EvaluationResult` shape
//! (<https://docs.aws.amazon.com/IAM/latest/APIReference/API_EvaluationResult.html>;
//! see that module and `tests/fixtures/aws_doctor/`). Every request is
//! verified by its SigV4 signature. The doctor, the adapter, the session
//! minting and the gate are the production code. **These runs prove the
//! doctor's logic, not any account**: the report marks every check that
//! reached an endpoint override `recorded`, and the tests assert that. The
//! real simulator and the canary on a real account are AWP6's entry
//! criteria.
//!
//! `aws_doctor_fails_a_deliberately_wrong_account`: the conforming account
//! passes with the bound printed (negative control); each wrong account
//! differs from it in one field of `AccountState` (or, for
//! `legacy-ambient`, in the host's credential source only) and fails exactly
//! the one check that names its requirement (vacuity guard). Falsifying
//! mutation (by hand, recorded in the milestone): skipping the simulator
//! step lets the IAM-touching account pass and turns that case red.
//!
//! `aws_launch_gate_refuses_a_stale_or_failed_doctor_result`: a launch with
//! no result, a stale result, a failed one (including a `legacy-ambient`
//! credential failure), one for another configuration and a recorded one
//! where a live one is required is refused with no EC2 or STS request; a
//! fresh passing result admits it (it reaches `RunInstances`); the named
//! override admits one launch, is recorded, and the next launch is refused
//! again. Falsifying mutation (by hand): ignoring the result's age turns the
//! stale case red.
//!
//! `aws_doctor_canary_launches_with_every_layer_and_is_torn_down`: the
//! canary keeps every layer (tags, a 15-minute deadline, terminate on
//! shutdown, the guest's dead-man) and the doctor tears it down and verifies
//! nothing remains; a teardown that leaves a volume fails it (negative
//! control). The reaper's part is shown on an orphaned expired run, which a
//! stand-in reaper removes while it leaves the unexpired canary alone; the
//! real reaper's removal on an account is AWP6's proof run.
//!
//! `aws_doctor_fails_an_image_or_snapshot_past_the_bound` (AWC-AREQ5 L1's
//! known gap): the managed images and snapshots are listed with the audit's
//! own listing (`collect_managed`) and judged by its expiry rule (`assess`,
//! the deadline capped at creation plus `limits.max_deadline`) with the
//! reaper's period plus grace as the grace; ones within the bound pass, an
//! unmanaged image is never listed (negative control), and an image and
//! snapshot past their deadline, or an image past the cap, fail the
//! `managed-images` check only.
//!
//! `aws_doctor_operator_calls_are_read_only` (the manager's condition): the
//! actions the doctor calls as the operator, from the recording account's
//! request log, are all in an explicit list of reads, and the report names
//! each check's identity.

#![cfg(unix)]

#[path = "support/aws_doctor_fake.rs"]
mod aws_doctor_fake;
mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ah_cloud_vm::aws::{
    AwsCredentialProvider, AwsCredentials, AwsEc2Config, AwsEc2Orchestrator, AwsEnvironment,
};
use ah_cloud_vm::aws_doctor::{
    Auditor, AuditorEndpoints, CanaryOptions, DoctorParameters, DoctorReport, DoctorRun,
    EvidenceMode, Verdict, run_doctor,
};
use ah_cloud_vm::aws_doctor_gate::{DoctorOverride, LaunchGate, OVERRIDE_LOG_FILE, save_result};
use ah_cloud_vm::aws_launch_contract::DEAD_MAN_DEADLINE_FILE;
use ah_cloud_vm::aws_session::{
    AwsCredentialConfig, AwsCredentialSource, AwsSessionContext, CredentialSelection,
    WebIdentityConfig,
};
use ah_cloud_vm::aws_teardown::TeardownPolicy;
use ah_cloud_vm::{CloudOrchestrator, UserDataLaunch};
use ah_vm::{VmCreateOptions, VmError, VmId};
use aws_doctor_fake::{AccountState, BOUNDARY_ARN, BUDGET, DoctorAccountFake, REAPER, ROLE_ARN};
use support::aws_fakes::{Ec2Fake, KeyRecord, StsFake, event_log, key_store};
use support::{TestLog, requests_for};

const ACCOUNT: &str = "123456789012";
const OIDC_TOKEN: &str = "awp3-doctor-oidc-token";
const OPERATOR_KEY: &str = "AKIAAWP3DOCTOROPER01";
const OPERATOR_SECRET: &str = "awp3DoctorOperatorSecretKey0123456789abc";
const LEGACY_KEY: &str = "AKIAAWP3DOCTORLEGACY";
const LEGACY_SECRET: &str = "awp3DoctorLegacySecretKey0123456789abcde";
const FINGERPRINT: &str = "fp-awp3-doctor";

struct World {
    sts: StsFake,
    ec2: Ec2Fake,
    account: DoctorAccountFake,
    auditor: Auditor,
    dir: tempfile::TempDir,
}

impl World {
    fn new(state: AccountState) -> Self {
        let keys = key_store();
        let events = event_log();
        let sts = StsFake::start(keys.clone(), events.clone(), ACCOUNT);
        sts.allow_role(ROLE_ARN);
        sts.accept_web_identity_token(OIDC_TOKEN);
        let ec2 = Ec2Fake::start_numbered(keys.clone(), events);
        for (id, secret, arn) in [
            (
                OPERATOR_KEY,
                OPERATOR_SECRET,
                "arn:aws:iam::123456789012:user/operator",
            ),
            (
                LEGACY_KEY,
                LEGACY_SECRET,
                "arn:aws:iam::123456789012:user/legacy",
            ),
        ] {
            keys.lock().unwrap().insert(
                id.into(),
                KeyRecord {
                    secret: secret.into(),
                    token: None,
                    arn: arn.into(),
                },
            );
        }
        let account = DoctorAccountFake::start(keys.clone(), state);
        let url = Some(account.url().to_string());
        let auditor = Auditor::new(
            Arc::new(AwsCredentialProvider::fixed(AwsCredentials {
                access_key_id: OPERATOR_KEY.into(),
                secret_access_key: OPERATOR_SECRET.into(),
                session_token: None,
                region: "us-east-1".into(),
                expiration: None,
            })),
            AuditorEndpoints {
                iam: url.clone(),
                sts: url.clone(),
                lambda: url.clone(),
                events: url.clone(),
                budgets: url.clone(),
                service_quotas: url,
            },
        );
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("oidc-token"), OIDC_TOKEN).unwrap();
        Self {
            sts,
            ec2,
            account,
            auditor,
            dir,
        }
    }

    fn doctor_dir(&self) -> std::path::PathBuf {
        self.dir.path().join("doctor")
    }

    /// The host's adapter through a contract source (`web-identity` assuming
    /// the provisioner role), with `extra` applied to its configuration.
    fn contract_adapter(&self, extra: impl FnOnce(&mut AwsEc2Config)) -> AwsEc2Orchestrator {
        let mut config = AwsEc2Config {
            credential: AwsCredentialConfig {
                selection: CredentialSelection::Session(AwsCredentialSource::WebIdentity),
                role_arn: Some(ROLE_ARN.to_string()),
                web_identity: WebIdentityConfig {
                    token_file: Some(self.dir.path().join("oidc-token")),
                    role_arn: None,
                },
                ..AwsCredentialConfig::default()
            },
            ..self.ec2.config()
        };
        extra(&mut config);
        AwsEc2Orchestrator::from_session_credentials(
            AwsEnvironment {
                endpoint_sts: Some(self.sts.url().to_string()),
                region: Some("us-east-1".to_string()),
                ..AwsEnvironment::default()
            },
            config,
            None,
        )
        .expect("the contract adapter")
    }

    /// The host's adapter with no `[cloud.aws.credential]` table and no
    /// vault: the compatibility rule resolves it to `legacy-ambient (not
    /// contract-conformant)` over the environment's key.
    fn legacy_adapter(&self, extra: impl FnOnce(&mut AwsEc2Config)) -> AwsEc2Orchestrator {
        let mut config = self.ec2.config();
        extra(&mut config);
        AwsEc2Orchestrator::from_credential_config(
            AwsEnvironment {
                access_key_id: Some(LEGACY_KEY.into()),
                secret_access_key: Some(LEGACY_SECRET.into()),
                region: Some("us-east-1".to_string()),
                ..AwsEnvironment::default()
            },
            config,
            None,
        )
        .expect("the legacy adapter")
    }

    fn doctor(&self, adapter: &AwsEc2Orchestrator, canary: Option<CanaryOptions>) -> DoctorReport {
        run_doctor(&DoctorRun {
            adapter,
            auditor: &self.auditor,
            params: &params(),
            config_fingerprint: FINGERPRINT,
            canary,
        })
    }
}

fn params() -> DoctorParameters {
    DoctorParameters {
        reaper_function: Some(REAPER.into()),
        budget_name: Some(BUDGET.into()),
        budget_cap: Some(10.0),
        boundary_arn: Some(BOUNDARY_ARN.into()),
        ..DoctorParameters::default()
    }
}

fn failed_ids(report: &DoctorReport) -> BTreeSet<String> {
    report.failed().iter().map(|c| c.id.clone()).collect()
}

#[test]
fn aws_doctor_fails_a_deliberately_wrong_account() {
    let log = TestLog::new("aws_doctor_fails_a_deliberately_wrong_account");

    // Negative control: the conforming account passes, with the bound.
    let world = World::new(AccountState::conforming());
    let report = world.doctor(&world.contract_adapter(|_| {}), None);
    log.line(report.render_text());
    assert!(
        report.passed,
        "the conforming account passes: {}",
        report.render_text()
    );
    let ids: Vec<&str> = report.checks.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "credential-source",
            "role-capabilities",
            "permission-boundary",
            "tag-enforcement",
            "reaper",
            "budget",
            "limits",
            "allowlists",
            "network",
            "managed-images"
        ],
        "one check per requirement of the contract"
    );
    assert!(
        report.checks.iter().all(|c| c.verdict == Verdict::Pass),
        "{}",
        report.render_text()
    );
    assert_eq!(report.bound.beyond_deadline_minutes, 15);
    assert_eq!(report.bound.max_lifetime_minutes, 4 * 60 + 15);
    assert!(report.render_text().contains("bound: no ah:managed resource outlives"));
    assert_eq!(report.provisioner_role.as_deref(), Some(ROLE_ARN));
    assert_eq!(report.account.as_deref(), Some(ACCOUNT));
    // The manager's condition: a run against recordings is never live.
    assert!(!report.live);
    assert!(report.render_text().contains("proves nothing about an account"));
    for check in &report.checks {
        assert_eq!(
            check.evidence.mode,
            EvidenceMode::Recorded,
            "{} reached only overrides: {:?}",
            check.id,
            check.evidence
        );
    }
    let json: serde_json::Value = serde_json::to_value(&report).unwrap();
    assert_eq!(json["checks"][0]["evidence"]["mode"], "recorded");
    assert_eq!(json["live"], false);
    let conforming = world;

    // Each wrong account: exactly one check fails, naming its requirement.
    let cases: Vec<(&str, AccountState, &str, &str)> = vec![
        (
            "a provisioner able to touch IAM",
            AccountState {
                provisioner_touches_iam: true,
                ..AccountState::conforming()
            },
            "role-capabilities",
            "AWC-AREQ3",
        ),
        (
            "a missing deadline tag condition",
            AccountState {
                deadline_tag_required: false,
                ..AccountState::conforming()
            },
            "tag-enforcement",
            "AWC-AREQ4",
        ),
        (
            "no reaper",
            AccountState {
                reaper: false,
                ..AccountState::conforming()
            },
            "reaper",
            "AWC-AREQ5 L3",
        ),
        (
            "no budget action",
            AccountState {
                budget_action: false,
                ..AccountState::conforming()
            },
            "budget",
            "AWC-AREQ5 L4",
        ),
        (
            "an extra region",
            AccountState {
                extra_region: Some("us-west-2".into()),
                ..AccountState::conforming()
            },
            "allowlists",
            "AWC-AREQ5 L5",
        ),
        (
            "an unbounded instance type",
            AccountState {
                unbounded_instance_types: true,
                ..AccountState::conforming()
            },
            "allowlists",
            "AWC-AREQ5 L5",
        ),
    ];
    for (what, state, check, requirement) in cases {
        let world = World::new(state);
        let report = world.doctor(&world.contract_adapter(|_| {}), None);
        log.line(format!("--- {what}\n{}", report.render_text()));
        assert!(!report.passed, "{what}: the doctor fails it");
        assert_eq!(
            failed_ids(&report),
            [check.to_string()].into(),
            "{what}: {}",
            report.render_text()
        );
        let failed = report.check(check).unwrap();
        assert_eq!(failed.requirement, requirement, "{what}");
        assert!(
            failed.remedy.is_some(),
            "{what}: the failure says how to fix it"
        );
        assert!(report.render_text().contains(&format!("[FAIL] {check} ({requirement})")));
    }

    // Vacuity guard (after the wrong accounts, so that the falsifying
    // mutation is seen at the case it names): the conforming account's
    // simulator answered all three decisions, every probe as the contract
    // expects.
    let decisions: BTreeSet<String> =
        conforming.account.simulated().into_iter().map(|(_, _, d)| d).collect();
    assert_eq!(
        decisions,
        ["allowed", "explicitDeny", "implicitDeny"].map(String::from).into()
    );
    assert!(
        conforming.account.simulated().len() >= 15,
        "{:?}",
        conforming.account.simulated()
    );

    // The host whose credential source resolves to legacy-ambient: the
    // account is the conforming one; only the host's configuration differs.
    let world = World::new(AccountState::conforming());
    let legacy = world.legacy_adapter(|_| {});
    let report = world.doctor(&legacy, None);
    log.line(format!("--- legacy-ambient\n{}", report.render_text()));
    assert_eq!(
        failed_ids(&report),
        ["credential-source".to_string()].into(),
        "{}",
        report.render_text()
    );
    let credential = report.check("credential-source").unwrap();
    assert_eq!(credential.requirement, "AWC-AREQ2");
    assert!(
        credential.summary.contains("legacy-ambient (not contract-conformant)"),
        "{}",
        credential.summary
    );
    let remedy = credential.remedy.as_deref().unwrap();
    assert!(
        remedy.contains("aws-provisioner") && remedy.contains("[cloud.aws.credential]"),
        "{remedy}"
    );
    assert_eq!(
        report.credential_source.as_deref(),
        Some("legacy-ambient (not contract-conformant)")
    );
}

fn launch(adapter: &AwsEc2Orchestrator, lease: &str) -> Result<VmId, VmError> {
    let opts = VmCreateOptions {
        name: Some("ah-awp3-gate-vm"),
        image: "ami-0awp3gate",
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        mounts: Vec::new(),
        ssh_user: None,
        cloud_init: None,
    };
    adapter
        .for_launch(AwsSessionContext::for_launch(lease, None).expect("a valid context"))?
        .create_vm_with_user_data(
            &opts,
            &UserDataLaunch {
                user_data: "#!/bin/sh\ntrue\n".into(),
                flavor: Some("t3.small".into()),
                terminate_on_guest_shutdown: true,
            },
            &BTreeMap::new(),
            &format!("client-token-{lease}"),
        )
}

#[test]
fn aws_launch_gate_refuses_a_stale_or_failed_doctor_result() {
    let log = TestLog::new("aws_launch_gate_refuses_a_stale_or_failed_doctor_result");
    let world = World::new(AccountState::conforming());
    let gate = |fingerprint: &str, require_live: bool| LaunchGate {
        dir: Some(world.doctor_dir()),
        max_age: Duration::from_secs(7 * 86_400),
        config_fingerprint: fingerprint.into(),
        require_live,
    };
    let passing = world.doctor(&world.contract_adapter(|_| {}), None);
    assert!(passing.passed, "{}", passing.render_text());
    let failing = world.doctor(&world.legacy_adapter(|_| {}), None);
    assert_eq!(
        failed_ids(&failing),
        ["credential-source".to_string()].into()
    );

    let traffic = |w: &World| (w.ec2.requests().len(), w.sts.issued().len());
    // A refused launch: the refusal names `expect`, and no EC2 or STS request
    // was made.
    let refused = |adapter: &AwsEc2Orchestrator, lease: &str, expect: &str| {
        let before = traffic(&world);
        let err = launch(adapter, lease).expect_err("the gate refuses the launch").to_string();
        log.line(format!("{lease}: {err}"));
        assert!(err.contains("refused by the doctor gate"), "{lease}: {err}");
        assert!(
            err.contains("run `ah cloud aws doctor`"),
            "{lease}: the refusal says how to fix it: {err}"
        );
        assert!(
            err.contains(expect),
            "{lease}: the refusal names `{expect}`: {err}"
        );
        assert_eq!(traffic(&world), before, "{lease}: no EC2 or STS request");
    };

    // 1. No result.
    let gated = world.contract_adapter(|c| c.launch_gate = Some(gate(FINGERPRINT, false)));
    refused(&gated, "lease-awp3-gate-none", "override name `missing`");

    // 2. A stale result: the passing one, eight days old.
    let mut stale = passing.clone();
    stale.checked_at = (chrono::Utc::now() - chrono::Duration::days(8))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    save_result(&world.doctor_dir(), &stale).unwrap();
    refused(&gated, "lease-awp3-gate-stale", "override name `stale`");

    // 3. A failed result: the legacy-ambient host's.
    save_result(&world.doctor_dir(), &failing).unwrap();
    refused(
        &gated,
        "lease-awp3-gate-failed",
        "override name `credential-source`",
    );
    let legacy_gated = world.legacy_adapter(|c| c.launch_gate = Some(gate(FINGERPRINT, false)));
    refused(
        &legacy_gated,
        "lease-awp3-gate-legacy",
        "legacy-ambient (not contract-conformant)",
    );

    // 4. A passing result for another configuration, and a recorded result
    // where a live one is required (every real launch).
    save_result(&world.doctor_dir(), &passing).unwrap();
    let other = world.contract_adapter(|c| c.launch_gate = Some(gate("fp-another", false)));
    refused(
        &other,
        "lease-awp3-gate-config",
        "override name `config-changed`",
    );
    let live = world.contract_adapter(|c| c.launch_gate = Some(gate(FINGERPRINT, true)));
    refused(
        &live,
        "lease-awp3-gate-recorded",
        "override name `recorded`",
    );

    // 5. A fresh passing result admits the launch: it reaches RunInstances.
    let before = requests_for(&world.ec2.requests(), "RunInstances").len();
    launch(&gated, "lease-awp3-gate-fresh").expect("a fresh passing result admits the launch");
    assert_eq!(
        requests_for(&world.ec2.requests(), "RunInstances").len(),
        before + 1
    );

    // 6. The named override: with the failed result stored, it admits one
    // launch, which is recorded; the next launch is refused again.
    save_result(&world.doctor_dir(), &failing).unwrap();
    let not_covering = world.contract_adapter(|c| {
        c.launch_gate = Some(gate(FINGERPRINT, false));
        c.doctor_override = DoctorOverride::new(vec!["stale".into()]);
    });
    refused(
        &not_covering,
        "lease-awp3-gate-wrong-override",
        "override name `credential-source`",
    );
    let overridden = world.contract_adapter(|c| {
        c.launch_gate = Some(gate(FINGERPRINT, false));
        c.doctor_override = DoctorOverride::new(vec!["credential-source".into()]);
    });
    let before = requests_for(&world.ec2.requests(), "RunInstances").len();
    launch(&overridden, "lease-awp3-gate-override").expect("the override admits one launch");
    assert_eq!(
        requests_for(&world.ec2.requests(), "RunInstances").len(),
        before + 1
    );
    let records = std::fs::read_to_string(world.doctor_dir().join(OVERRIDE_LOG_FILE)).unwrap();
    log.line(format!("override log: {records}"));
    let lines: Vec<serde_json::Value> =
        records.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(lines.len(), 1, "one override recorded: {records}");
    assert_eq!(
        lines[0]["overridden"],
        serde_json::json!(["credential-source"])
    );
    assert_eq!(lines[0]["run"], "lease-awp3-gate-override");
    assert_eq!(lines[0]["blocks"][0]["name"], "credential-source");
    // Negative control: the override does not persist to the next launch.
    refused(
        &overridden,
        "lease-awp3-gate-after-override",
        "override name `credential-source`",
    );
    let again = std::fs::read_to_string(world.doctor_dir().join(OVERRIDE_LOG_FILE)).unwrap();
    assert_eq!(again.lines().count(), 1);
}

/// A stand-in for the account's reaper (L3): until `stop`, it terminates
/// (as its `TerminateInstances` would) every running `ah:managed` instance
/// whose deadline tag has passed, and nothing else.
fn stand_in_reaper(ec2: &Ec2Fake, stop: &AtomicBool, reaped: &Mutex<Vec<String>>) {
    while !stop.load(Ordering::SeqCst) {
        for instance in ec2.instances() {
            let managed = instance.tags.get("ah:managed").map(String::as_str) == Some("true");
            let expired = instance
                .tags
                .get("ah:deadline")
                .and_then(|d| chrono::DateTime::parse_from_rfc3339(d).ok())
                .is_some_and(|d| d.with_timezone(&chrono::Utc) < chrono::Utc::now());
            if managed && expired && instance.state == "running" {
                ec2.set_state(&instance.id, "terminated");
                reaped.lock().unwrap().push(instance.id.clone());
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn quick_canary() -> CanaryOptions {
    CanaryOptions {
        teardown: TeardownPolicy {
            attempts: 3,
            first_backoff: Duration::from_millis(20),
            max_backoff: Duration::from_millis(50),
        },
        ..CanaryOptions::default()
    }
}

/// The canary keeps every layer and is torn down by the doctor itself; the
/// reaper's part is shown separately, on an orphaned expired run, which the
/// stand-in reaper removes while it leaves the canary (not expired) alone.
#[test]
fn aws_doctor_canary_launches_with_every_layer_and_is_torn_down() {
    let log = TestLog::new("aws_doctor_canary_launches_with_every_layer_and_is_torn_down");
    let world = World::new(AccountState::conforming());
    let expired = (chrono::Utc::now() - chrono::Duration::minutes(30))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    world.ec2.seed_instance(
        "i-0awp3orphan",
        "t3.small",
        "running",
        &[
            ("ah:managed", "true"),
            ("ah:run", "lease-awp3-orphan"),
            ("ah:deadline", expired.as_str()),
        ],
    );
    let adapter = world.contract_adapter(|_| {});
    let stop = AtomicBool::new(false);
    let reaped = Mutex::new(Vec::new());
    let report = std::thread::scope(|scope| {
        scope.spawn(|| stand_in_reaper(&world.ec2, &stop, &reaped));
        // The orphan is removed by the reaper before the doctor starts.
        let started = std::time::Instant::now();
        while reaped.lock().unwrap().is_empty() && started.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let report = world.doctor(&adapter, Some(quick_canary()));
        stop.store(true, Ordering::SeqCst);
        report
    });
    log.line(report.render_text());
    assert_eq!(
        *reaped.lock().unwrap(),
        ["i-0awp3orphan"],
        "the reaper removed the orphan only"
    );
    let canary = report.check("canary").expect("the canary ran");
    assert_eq!(canary.verdict, Verdict::Pass, "{}", report.render_text());
    assert_eq!(canary.identity, "provisioner");
    let runs = requests_for(&world.ec2.requests(), "RunInstances");
    assert_eq!(runs.len(), 1);
    let run = &runs[0];
    assert_eq!(
        run.get("InstanceType").map(String::as_str),
        Some("t3.small")
    );
    assert_eq!(
        run.get("InstanceInitiatedShutdownBehavior").map(String::as_str),
        Some("terminate")
    );
    let user_data =
        String::from_utf8(ah_cloud_bootstrap::base64_decode(run.get("UserData").unwrap()).unwrap())
            .unwrap();
    assert!(
        user_data.contains(DEAD_MAN_DEADLINE_FILE),
        "the canary keeps the dead-man"
    );
    // Its deadline is about 15 minutes away.
    let canary_instance = world
        .ec2
        .instances()
        .into_iter()
        .find(|i| i.tags.get("ah:run").is_some_and(|r| r.starts_with("doctor-canary-")))
        .unwrap();
    let deadline = chrono::DateTime::parse_from_rfc3339(&canary_instance.tags["ah:deadline"])
        .unwrap()
        .with_timezone(&chrono::Utc);
    let left = deadline - chrono::Utc::now();
    assert!(
        left > chrono::Duration::minutes(13) && left <= chrono::Duration::minutes(15),
        "{left}"
    );
    // The doctor tore it down itself (the reaper did not touch it).
    let terminates = requests_for(&world.ec2.requests(), "TerminateInstances");
    assert_eq!(terminates.len(), 1);
    assert_eq!(terminates[0].get("InstanceId.1"), Some(&canary_instance.id));
    assert_eq!(canary_instance.state, "terminated");

    // Negative control: a teardown that leaves a volume behind fails it.
    let world = World::new(AccountState::conforming());
    world.ec2.with_inventory(|inv| inv.keep_volumes_after_termination = true);
    let report = world.doctor(&world.contract_adapter(|_| {}), Some(quick_canary()));
    log.line(report.render_text());
    let canary = report.check("canary").unwrap();
    assert_eq!(canary.verdict, Verdict::Fail, "{}", report.render_text());
    assert!(
        canary.summary.contains("teardown left resources"),
        "{}",
        canary.summary
    );
}

/// A whole-second UTC time `minutes` from now, as the deadline tag carries
/// it.
fn minutes_from_now(minutes: i64) -> String {
    (chrono::Utc::now() + chrono::Duration::minutes(minutes))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// AWC-AREQ5 L1's known gap: the managed images and snapshots, judged by the
/// audit's listing and expiry rule with `reaper.period` plus `reaper.grace`
/// (15 minutes here) as the grace.
#[test]
fn aws_doctor_fails_an_image_or_snapshot_past_the_bound() {
    let log = TestLog::new("aws_doctor_fails_an_image_or_snapshot_past_the_bound");
    let created = minutes_from_now(-60);
    let managed = |run: &'static str, deadline: &str| {
        vec![
            ("ah:managed", "true".to_string()),
            ("ah:run", run.to_string()),
            ("ah:deadline", deadline.to_string()),
        ]
    };
    let seed = |world: &World, kind: &str, id: &str, tags: &[(&str, String)], created: &str| {
        let tags: Vec<(&str, &str)> = tags.iter().map(|(k, v)| (*k, v.as_str())).collect();
        world.ec2.seed_resource(kind, id, &tags, created, &[]);
    };

    // Negative control: an image before its deadline, and a snapshot ten
    // minutes past it (within the bound), pass; an unmanaged image long past
    // its deadline is never listed.
    let world = World::new(AccountState::conforming());
    seed(
        &world,
        "image",
        "ami-0doctorlive",
        &managed("lease-doctor-live", &minutes_from_now(30)),
        &created,
    );
    seed(
        &world,
        "snapshot",
        "snap-0doctorlive",
        &managed("lease-doctor-live", &minutes_from_now(-10)),
        &created,
    );
    seed(
        &world,
        "image",
        "ami-0doctorunmanaged",
        &[
            ("ah:run", "lease-doctor-x".to_string()),
            ("ah:deadline", minutes_from_now(-120)),
        ],
        &created,
    );
    let report = world.doctor(&world.contract_adapter(|_| {}), None);
    log.line(report.render_text());
    assert!(report.passed, "{}", report.render_text());
    let images = report.check("managed-images").unwrap();
    assert_eq!(images.verdict, Verdict::Pass);
    // Vacuity guard: both managed ones were listed, the unmanaged one not.
    for id in ["ami-0doctorlive", "snap-0doctorlive"] {
        assert!(
            images.details.iter().any(|d| d.contains(id)),
            "{id}: {:?}",
            images.details
        );
    }
    assert!(
        !images.details.iter().any(|d| d.contains("ami-0doctorunmanaged")),
        "{:?}",
        images.details
    );

    // The wrong account: an image and its snapshot twenty minutes past their
    // deadline, and an image whose deadline tag is far off but which was
    // created longer ago than limits.max_deadline (4 h) plus the bound (the
    // audit's cap), fail the one check that names AWC-AREQ5 L1.
    let world = World::new(AccountState::conforming());
    seed(
        &world,
        "image",
        "ami-0doctorleak",
        &managed("lease-doctor-leak", &minutes_from_now(-20)),
        &created,
    );
    seed(
        &world,
        "snapshot",
        "snap-0doctorleak",
        &managed("lease-doctor-leak", &minutes_from_now(-20)),
        &created,
    );
    seed(
        &world,
        "image",
        "ami-0doctorcapped",
        &managed("lease-doctor-capped", &minutes_from_now(24 * 60)),
        &minutes_from_now(-(4 * 60 + 20)),
    );
    let report = world.doctor(&world.contract_adapter(|_| {}), None);
    log.line(report.render_text());
    assert_eq!(
        failed_ids(&report),
        ["managed-images".to_string()].into(),
        "{}",
        report.render_text()
    );
    let images = report.check("managed-images").unwrap();
    assert_eq!(images.requirement, "AWC-AREQ5 L1");
    for id in ["ami-0doctorleak", "snap-0doctorleak", "ami-0doctorcapped"] {
        assert!(images.summary.contains(id), "{id}: {}", images.summary);
    }
    assert!(
        images.remedy.as_deref().is_some_and(|r| r.contains("ah cloud aws reap")),
        "{:?}",
        images.remedy
    );
}

/// The manager's condition: the operator identity only reads.
#[test]
fn aws_doctor_operator_calls_are_read_only() {
    let log = TestLog::new("aws_doctor_operator_calls_are_read_only");
    // Every action the doctor may call as the operator, each a read.
    const ALLOWED: &[&str] = &[
        "sts:GetCallerIdentity",
        "iam:GetRole",
        "iam:SimulatePrincipalPolicy",
        "lambda:GetFunction",
        "events:ListRuleNamesByTarget",
        "events:DescribeRule",
        "budgets:DescribeBudget",
        "budgets:DescribeBudgetActionsForBudget",
        "servicequotas:GetServiceQuota",
    ];
    let is_read = |action: &str| {
        let op = action.split(':').nth(1).unwrap_or_default();
        ["Get", "List", "Describe", "Simulate"].iter().any(|p| op.starts_with(p))
    };
    assert!(ALLOWED.iter().all(|a| is_read(a)));
    let world = World::new(AccountState::conforming());
    let report = world.doctor(&world.contract_adapter(|_| {}), None);
    assert!(report.passed, "{}", report.render_text());
    let called: BTreeSet<String> = world.account.operator_actions().into_iter().collect();
    log.line(format!("operator actions: {called:?}"));
    // Vacuity guard: every service was called.
    for service in ["sts", "iam", "lambda", "events", "budgets", "servicequotas"] {
        assert!(
            called.iter().any(|a| a.starts_with(&format!("{service}:"))),
            "{service}: {called:?}"
        );
    }
    for action in &called {
        assert!(
            ALLOWED.contains(&action.as_str()) && is_read(action),
            "not a read: {action}"
        );
    }
    // The provisioner's EC2 calls of the read-only checks are reads too.
    for req in world.ec2.requests() {
        let action = support::action_of(&req);
        assert!(
            action.starts_with("Describe"),
            "the doctor (no canary) made EC2 {action}"
        );
    }
    // The report names each check's identity.
    assert_eq!(
        report.operator_identity.as_deref(),
        Some("arn:aws:iam::123456789012:user/operator")
    );
    assert!(
        report
            .provisioner_identity
            .as_deref()
            .is_some_and(|p| p.contains(":assumed-role/ah-provisioner/"))
    );
    assert_eq!(report.check("budget").unwrap().identity, "operator");
    assert_eq!(report.check("network").unwrap().identity, "provisioner");
    assert_eq!(
        report.check("limits").unwrap().identity,
        "operator+provisioner"
    );
    let text = report.render_text();
    assert!(
        text.contains("as: operator arn:aws:iam::123456789012:user/operator"),
        "{text}"
    );
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(json["checks"][1]["identity"], "operator");
}
