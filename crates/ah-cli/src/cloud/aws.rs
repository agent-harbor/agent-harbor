// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cloud aws doctor`, `ah cloud aws audit` and `ah cloud aws reap
//! [--run <id>|--all-expired]` (`specs/CLI/cloud-aws.md`;
//! `specs/Cloud-VM-AWS-Account-Contract.md`, AWC-AREQ5 "Audit", AWC-AREQ6
//! and AWC-AREQ7, "The doctor" and "Audit and reap"; AWP3), and the
//! `ah agent start` flag that overrides the doctor's launch gate.
//!
//! A thin front end: the adapter is built as a launch builds it
//! ([`crate::agent::cloud_vm_session_launcher::aws_ec2_orchestrator`] over the
//! host's `[cloud.aws]`), so the same credential source mints the sessions,
//! and the work is [`ah_cloud_vm::aws_doctor::run_doctor`],
//! [`ah_cloud_vm::aws::AwsEc2Orchestrator::audit`] and
//! [`ah_cloud_vm::aws::AwsEc2Orchestrator::reap`]. The adapter makes
//! blocking HTTP calls, so everything runs on a blocking thread.
//!
//! Exit status: 0 when the command did all it was asked (a reap's deferred
//! deletes included: a later reap retries them; a doctor whose every check
//! passed); 1 (`aws_doctor_failed`) when the doctor printed its report and a
//! check failed; 14 (`aws_incomplete`) when it printed its report but a
//! region or the ledgers could not be read, a delete failed, or the doctor's
//! result could not be stored for the launch gate; 5 (`aws`) when nothing
//! could start (configuration, credentials); 2 for usage.

use std::path::PathBuf;
use std::time::Duration;

use ah_cloud_vm::aws_audit::{
    AuditPolicy, AuditReport, AuditedResource, ReapOptions, ReapReport, ReapScope,
};
use ah_cloud_vm::aws_doctor::{
    Auditor, CanaryOptions, DoctorParameters, DoctorReport, DoctorRun, run_doctor,
};
use clap::{Args, Subcommand};

use super::commands::CloudCommandFailed;
use crate::rest_cli::{write_stderr_line, write_stdout_line};

/// `ah agent start`'s AWS flag: the doctor gate's override for its one
/// launch.
#[derive(Args, Debug, Clone, Default)]
pub struct AwsStartFlags {
    /// Override the `ah cloud aws doctor` launch gate for this command's one
    /// AWS launch (`--vm-orchestrator aws-ec2`), naming every reason the gate
    /// gives (`missing`, `stale`, `config-changed`, `recorded`, or a failed
    /// check's id such as `credential-source`; comma-separated or repeated).
    /// The override admits one launch and is recorded in
    /// `<state>/cloud/aws/doctor/overrides.jsonl`
    /// (`specs/Cloud-VM-AWS-Account-Contract.md`, AWC-AREQ6).
    #[arg(
        long = "aws-doctor-override",
        value_name = "NAME",
        value_delimiter = ','
    )]
    pub aws_doctor_override: Vec<String>,
}

impl AwsStartFlags {
    /// The host's AWS adapter configuration
    /// (`aws_ec2_config_from_host`) carrying this command's override, which
    /// the first gated launch uses up.
    pub fn config(&self) -> anyhow::Result<ah_cloud_vm::aws::AwsEc2Config> {
        let mut config = crate::agent::cloud_vm_session_launcher::aws_ec2_config_from_host()?;
        config.doctor_override =
            ah_cloud_vm::aws_doctor_gate::DoctorOverride::new(self.aws_doctor_override.clone());
        Ok(config)
    }
}

/// `ah cloud aws` subcommands.
#[derive(Subcommand, Clone, Debug)]
pub enum AwsCommands {
    /// Check the account against the contract and store the result for the
    /// launch gate
    ///
    /// One read-only check per requirement (pass, fail or not-applicable,
    /// each naming the identity it ran as and whether it ran live or against
    /// recordings), the computed bound, and with `--canary` a real-shaped
    /// launch the doctor tears down itself. Exits 0 when every check passes
    /// and 1 when one fails. `--json` prints the report as JSON.
    Doctor(DoctorArgs),
    /// List every `ah:managed` resource in every allowed region and every
    /// entry the local run ledgers hold open
    ///
    /// Read-only. Each resource is marked live, within-grace, expired or
    /// unreapable against its deadline tag, capped at its creation time
    /// plus `limits.max_deadline`. `--json` prints one JSON document.
    Audit(AuditArgs),
    /// Delete `ah:managed` resources: every expired one (`--all-expired`), or
    /// every one of a run whatever its deadline (`--run`)
    ///
    /// Instances first, then addresses, images, snapshots, volumes, network
    /// interfaces, security groups and key pairs, each through a session
    /// narrowed to its run, and each closed in its run's ledger. A delete a
    /// dependency still blocks is deferred: run the reap again. Before the
    /// first delete in a region, what it will delete there is printed to
    /// stderr, each resource with its expiry and deadline. `--json` prints
    /// one JSON document.
    Reap(ReapArgs),
}

/// `ah cloud aws doctor`.
#[derive(Args, Clone, Debug)]
pub struct DoctorArgs {
    /// Also run the canary: the smallest allowed instance with a 15-minute
    /// deadline and every layer of a contract launch (the guest's dead-man
    /// included), torn down by the doctor and verified gone (costs cents;
    /// runs only when every other check passed)
    #[arg(long)]
    pub canary: bool,
}

/// `ah cloud aws audit`.
#[derive(Args, Clone, Debug)]
pub struct AuditArgs {
    /// How long after its deadline a resource counts as expired (seconds, or
    /// `<n>s`, `<n>m`, `<n>h`; `0` for none): the contract's `reaper.grace`
    #[arg(long, value_name = "DURATION", default_value = "5m", value_parser = parse_grace)]
    pub grace: Duration,
}

/// `ah cloud aws reap`.
#[derive(Args, Clone, Debug)]
#[command(group(clap::ArgGroup::new("target").required(true).multiple(false)))]
pub struct ReapArgs {
    /// Delete every managed resource of this run (its `ah:run` tag),
    /// whatever its deadline: the run's teardown, retried by hand
    #[arg(long, value_name = "RUN", group = "target")]
    pub run: Option<String>,
    /// Delete every managed resource past its deadline plus the grace
    #[arg(long, group = "target")]
    pub all_expired: bool,
    /// How long after its deadline a resource counts as expired
    /// (`--all-expired`; same form as for `audit`)
    #[arg(long, value_name = "DURATION", default_value = "5m", value_parser = parse_grace)]
    pub grace: Duration,
    /// How long to wait for terminated instances before deleting what they
    /// held (same form; what is still held after it is deferred)
    #[arg(long, value_name = "DURATION", default_value = "5m", value_parser = parse_grace)]
    pub termination_wait: Duration,
}

/// A duration flag: `0`, whole seconds, or `<n>s`, `<n>m`, `<n>h` (the form
/// of `[cloud.aws.limits] max-deadline`).
fn parse_grace(text: &str) -> Result<Duration, String> {
    if text.trim() == "0" {
        return Ok(Duration::ZERO);
    }
    ah_cloud_vm::aws_tags::parse_duration(&serde_json::Value::String(text.to_string()))
        .ok_or_else(|| format!("`{text}` is not a duration: use seconds, or <n>s, <n>m or <n>h"))
}

/// Run `ah cloud aws <subcommand>`; `json` is the global `--json`.
pub async fn run(command: AwsCommands, json: bool) -> Result<(), CloudCommandFailed> {
    let fail = move |code: &str, message: String| CloudCommandFailed::new(code, message, json);
    let outcome = tokio::task::spawn_blocking(move || run_blocking(command))
        .await
        .map_err(|e| fail("aws", format!("the AWS command did not finish: {e}")))?
        .map_err(|e| fail("aws", format!("{e:#}")))?;
    let (text, complete) = match &outcome {
        Outcome::Doctor(report, stored) => (render_doctor(report, stored, json), stored.is_ok()),
        Outcome::Audit(report) => (render_audit(report, json), report.complete()),
        Outcome::Reap(report) => (render_reap(report, json), report.succeeded()),
    };
    write_stdout_line(text.map_err(|e| fail("output", format!("{e:#}")))?)
        .map_err(|e| fail("output", format!("{e:#}")))?;
    let failed = match outcome {
        // A result the gate cannot read is worse than a failed check: the
        // gate would refuse every launch for a reason the report does not
        // show, so it is reported first.
        Outcome::Doctor(_, Err(e)) => Some(fail(
            "aws_incomplete",
            format!("the doctor's result was not stored, so the launch gate cannot use it: {e}"),
        )),
        Outcome::Doctor(report, Ok(_)) if !report.passed => Some(fail(
            "aws_doctor_failed",
            format!(
                "the doctor failed: {}",
                report.failed().iter().map(|c| c.id.as_str()).collect::<Vec<_>>().join(", ")
            ),
        )),
        _ if complete => None,
        Outcome::Audit(_) => Some(fail(
            "aws_incomplete",
            "the audit could not read every region or ledger".to_string(),
        )),
        _ => Some(fail(
            "aws_incomplete",
            "the reap could not read every region, or a delete failed".to_string(),
        )),
    };
    match failed {
        None => Ok(()),
        Some(mut failed) => {
            failed.answered = true;
            Err(failed)
        }
    }
}

enum Outcome {
    /// The report, and where it was stored for the launch gate (or why not).
    Doctor(Box<DoctorReport>, Result<PathBuf, String>),
    Audit(AuditReport),
    Reap(ReapReport),
}

fn run_blocking(command: AwsCommands) -> anyhow::Result<Outcome> {
    use crate::agent::cloud_vm_session_launcher::{aws_ec2_config_from_host, aws_ec2_orchestrator};
    let adapter = aws_ec2_orchestrator(aws_ec2_config_from_host()?)?;
    adapter.log_credential_source(None);
    let now = chrono::Utc::now();
    Ok(match command {
        AwsCommands::Doctor(args) => {
            let (report, stored) = doctor(&adapter, args.canary)?;
            Outcome::Doctor(Box::new(report), stored)
        }
        AwsCommands::Audit(args) => {
            let policy = AuditPolicy::for_adapter(&adapter, args.grace);
            Outcome::Audit(adapter.audit(&policy, now))
        }
        AwsCommands::Reap(args) => {
            let policy = AuditPolicy::for_adapter(&adapter, args.grace);
            let scope = match args.run {
                Some(run) => ReapScope::Run(run),
                None => ReapScope::AllExpired,
            };
            let options = ReapOptions {
                termination_wait: args.termination_wait,
                ..ReapOptions::default()
            };
            let label = match &scope {
                ReapScope::Run(run) => format!("reap --run {run}"),
                ReapScope::AllExpired => "reap --all-expired".to_string(),
            };
            Outcome::Reap(adapter.reap_with_plan(
                &policy,
                &scope,
                &options,
                now,
                &mut |region, planned| {
                    // stderr, so `--json` keeps one document on stdout. A
                    // preview that cannot be written stops nothing: the
                    // report lists every delete again.
                    if let Err(e) = write_stderr_line(render_plan(&label, region, planned)) {
                        tracing::warn!(error = %e, "the reap's plan could not be printed");
                    }
                },
            ))
        }
    })
}

/// Run the doctor with `adapter` (the host's) and the operator's own
/// identity, and store its result for the launch gate.
fn doctor(
    adapter: &ah_cloud_vm::aws::AwsEc2Orchestrator,
    canary: bool,
) -> anyhow::Result<(DoctorReport, Result<PathBuf, String>)> {
    let host = crate::config::load_host_config()
        .map_err(|e| anyhow::anyhow!("the host configuration: {e:#}"))?
        .resolved_json;
    let table = host.pointer("/cloud/aws").cloned().unwrap_or(serde_json::Value::Null);
    let params = DoctorParameters::from_config_table(&table)
        .map_err(|e| anyhow::anyhow!("invalid AWS doctor configuration: {e}"))?;
    let auditor = Auditor::from_process().map_err(|e| anyhow::anyhow!(e))?;
    let fingerprint = crate::agent::cloud_vm_session_launcher::aws_config_fingerprint(&table);
    let report = run_doctor(&DoctorRun {
        adapter,
        auditor: &auditor,
        params: &params,
        config_fingerprint: &fingerprint,
        canary: canary.then(CanaryOptions::default),
    });
    let stored = ah_cloud_vm::aws_doctor_gate::default_doctor_dir()
        .ok_or_else(|| "this platform has no state directory".to_string())
        .and_then(|dir| {
            ah_cloud_vm::aws_doctor_gate::save_result(&dir, &report).map_err(|e| e.to_string())
        });
    Ok((report, stored))
}

/// The doctor's report as JSON (the stored document), or as text with where
/// it was stored.
fn render_doctor(
    report: &DoctorReport,
    stored: &Result<PathBuf, String>,
    json: bool,
) -> anyhow::Result<String> {
    if json {
        return Ok(serde_json::to_string_pretty(report)?);
    }
    let mut text = report.render_text();
    match stored {
        Ok(path) => text.push_str(&format!("result stored in {}", path.display())),
        Err(e) => text.push_str(&format!("the result could not be stored: {e}")),
    }
    Ok(text)
}

/// The audit as JSON, or as one line per resource and ledger entry.
fn render_audit(report: &AuditReport, json: bool) -> anyhow::Result<String> {
    if json {
        return Ok(serde_json::to_string_pretty(report)?);
    }
    let mut lines = vec![format!(
        "{} managed resources in {} ({} expired; grace {}s, max deadline {}s)",
        report.resources.len(),
        report.regions.join(", "),
        report.expired,
        report.grace_secs,
        report.max_deadline_secs,
    )];
    for r in &report.resources {
        lines.push(format!(
            "  {:<9} {} {} {} run={} deadline={}{}",
            serde_plain(&r.expiry),
            r.kind,
            r.id,
            r.region,
            r.run.as_deref().unwrap_or("-"),
            r.effective_deadline.as_deref().unwrap_or("-"),
            r.ledger.map(|l| format!(" ledger={}", serde_plain(&l))).unwrap_or_default(),
        ));
    }
    for ledger in &report.ledgers {
        lines.push(format!(
            "ledger {} ({}): {} open{}{}",
            ledger.run,
            ledger.file,
            ledger.open.len(),
            if ledger.skipped_lines > 0 {
                format!(", {} torn lines skipped", ledger.skipped_lines)
            } else {
                String::new()
            },
            ledger
                .error
                .as_deref()
                .map(|e| format!(", unreadable: {e}"))
                .unwrap_or_default(),
        ));
        for entry in &ledger.open {
            lines.push(format!(
                "  open {} {} {} {}",
                entry.kind,
                entry.id,
                entry.region,
                match entry.exists {
                    Some(true) => "in the account",
                    Some(false) => "not in the account",
                    None => "not checked",
                }
            ));
        }
    }
    for e in &report.errors {
        lines.push(format!("error: {} {}: {}", e.region, e.kind, e.error));
    }
    Ok(lines.join("\n"))
}

/// What a reap will delete in `region`, printed before its first delete
/// there: `--run` deletes resources whose deadline has not come, so the
/// operator sees each one's expiry and effective deadline first.
fn render_plan(label: &str, region: &str, planned: &[AuditedResource]) -> String {
    let mut lines = vec![format!(
        "{label}: will delete {} resource{} in {region}:",
        planned.len(),
        if planned.len() == 1 { "" } else { "s" },
    )];
    for r in planned {
        lines.push(format!(
            "  will delete {} {} run={} expiry={} deadline={}",
            r.kind,
            r.id,
            r.run.as_deref().unwrap_or("-"),
            serde_plain(&r.expiry),
            r.effective_deadline.as_deref().unwrap_or("-"),
        ));
    }
    lines.join("\n")
}

/// The reap as JSON, or as one line per outcome.
fn render_reap(report: &ReapReport, json: bool) -> anyhow::Result<String> {
    if json {
        return Ok(serde_json::to_string_pretty(report)?);
    }
    let mut lines = vec![format!(
        "reap ({}{}) in {}: {} deleted, {} gone, {} deferred, {} failed, {} kept, {} unreapable",
        report.scope,
        report.run.as_deref().map(|r| format!(" {r}")).unwrap_or_default(),
        report.regions.join(", "),
        report.deleted.len(),
        report.gone.len(),
        report.deferred.len(),
        report.failed.len(),
        report.kept.len(),
        report.unreapable.len(),
    )];
    for o in report
        .deleted
        .iter()
        .chain(&report.gone)
        .chain(&report.deferred)
        .chain(&report.failed)
    {
        lines.push(format!(
            "  {:<8} {} {} {} run={} expiry={} deadline={}{}",
            serde_plain(&o.result),
            o.kind,
            o.id,
            o.region,
            o.run,
            serde_plain(&o.expiry),
            o.effective_deadline.as_deref().unwrap_or("-"),
            if o.detail.is_empty() {
                String::new()
            } else {
                format!(" ({})", o.detail)
            },
        ));
    }
    for r in &report.unreapable {
        lines.push(format!("  unreapable {} {}: {}", r.kind, r.id, r.reason));
    }
    for e in &report.errors {
        lines.push(format!("error: {} {}: {}", e.region, e.kind, e.error));
    }
    if !report.deferred.is_empty() {
        lines.push("deferred deletes wait on a dependency: run the reap again".to_string());
    }
    Ok(lines.join("\n"))
}

/// A unit enum's serde name (`expired`, `deleted`).
fn serde_plain<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_cloud_vm::aws_audit::{DEFAULT_GRACE, DEFAULT_TERMINATION_WAIT};
    use clap::Parser;

    #[derive(Parser, Debug)]
    struct Cli {
        #[command(subcommand)]
        command: AwsCommands,
    }

    #[test]
    fn reap_takes_exactly_one_target() {
        assert!(Cli::try_parse_from(["aws", "reap"]).is_err());
        assert!(Cli::try_parse_from(["aws", "reap", "--run", "r", "--all-expired"]).is_err());
        let Ok(Cli {
            command: AwsCommands::Reap(args),
        }) = Cli::try_parse_from(["aws", "reap", "--run", "lease-1"])
        else {
            panic!("--run parses");
        };
        assert_eq!(args.run.as_deref(), Some("lease-1"));
        assert_eq!(args.grace, DEFAULT_GRACE);
        assert_eq!(args.termination_wait, DEFAULT_TERMINATION_WAIT);
        assert!(Cli::try_parse_from(["aws", "reap", "--all-expired", "--grace", "0"]).is_ok());
    }

    #[test]
    fn the_plan_names_each_resource_with_its_expiry_and_deadline() {
        use ah_cloud_vm::aws_audit::Expiry;
        let resource = AuditedResource {
            kind: "security-group".into(),
            id: "sg-1".into(),
            region: "us-east-1".into(),
            run: Some("lease-1".into()),
            session: None,
            deadline: Some("2026-12-05T14:00:00Z".into()),
            created_at: None,
            effective_deadline: Some("2026-12-05T14:00:00Z".into()),
            expiry: Expiry::Live,
            reason: "before the deadline".into(),
            state: None,
            ledger: None,
        };
        let text = render_plan("reap --run lease-1", "us-east-1", &[resource]);
        assert_eq!(
            text,
            "reap --run lease-1: will delete 1 resource in us-east-1:\n  will delete \
             security-group sg-1 run=lease-1 expiry=live deadline=2026-12-05T14:00:00Z"
        );
    }

    #[test]
    fn durations_take_the_max_deadline_form() {
        assert_eq!(parse_grace("0"), Ok(Duration::ZERO));
        assert_eq!(parse_grace("90"), Ok(Duration::from_secs(90)));
        assert_eq!(parse_grace("10m"), Ok(Duration::from_secs(600)));
        assert!(parse_grace("soon").is_err());
    }

    /// `ah cloud aws doctor`, with the global `--json` the top-level command
    /// declares (`ah_cli::Cli`), parses as the doctor in the one `aws` enum
    /// beside `audit` and `reap`.
    #[test]
    fn aws_doctor_parses_its_flags() {
        #[derive(clap::Parser)]
        struct Top {
            #[arg(long, global = true)]
            json: bool,
            #[command(subcommand)]
            command: TopCommands,
        }
        #[derive(clap::Subcommand)]
        enum TopCommands {
            Cloud {
                #[command(subcommand)]
                subcommand: crate::cloud::commands::CloudCommands,
            },
        }
        let top =
            Top::try_parse_from(["ah", "cloud", "aws", "doctor", "--json", "--canary"]).unwrap();
        assert!(top.json, "--json is the global flag");
        let TopCommands::Cloud { subcommand } = top.command;
        let crate::cloud::commands::CloudCommands::Aws {
            command: AwsCommands::Doctor(doctor),
        } = subcommand
        else {
            panic!("`ah cloud aws doctor` parses as the AWS doctor");
        };
        assert!(doctor.canary);
        let Ok(Cli {
            command: AwsCommands::Doctor(plain),
        }) = Cli::try_parse_from(["aws", "doctor"])
        else {
            panic!("`doctor` parses without flags");
        };
        assert!(!plain.canary);
    }

    #[test]
    fn aws_start_flag_names_the_overridden_reasons() {
        #[derive(clap::Parser)]
        struct Start {
            #[command(flatten)]
            aws: AwsStartFlags,
        }
        let start = Start::try_parse_from([
            "start",
            "--aws-doctor-override",
            "stale,credential-source",
            "--aws-doctor-override",
            "recorded",
        ])
        .unwrap();
        assert_eq!(
            start.aws.aws_doctor_override,
            ["stale", "credential-source", "recorded"]
        );
        let none = Start::try_parse_from(["start"]).unwrap();
        assert!(none.aws.aws_doctor_override.is_empty());
    }

    #[test]
    fn aws_config_sets_the_doctor_gate_only_for_real_launches() {
        use crate::agent::cloud_vm_session_launcher::{
            aws_config_fingerprint, aws_ec2_config_from,
        };
        let table = serde_json::json!({"doctor": {"max-age-days": 2}, "limits": {"instances": 2}});
        let real = aws_ec2_config_from(&table, None).unwrap();
        let gate = real.launch_gate.expect("a real launch is gated");
        assert_eq!(gate.max_age, Duration::from_secs(2 * 86_400));
        assert!(gate.require_live);
        assert_eq!(gate.config_fingerprint, aws_config_fingerprint(&table));
        let mock = aws_ec2_config_from(&table, Some("http://127.0.0.1:1".into())).unwrap();
        assert!(
            mock.launch_gate.is_none(),
            "an endpoint override is a mock lane: no gate"
        );
        // The fingerprint follows the configuration.
        let other = serde_json::json!({"doctor": {"max-age-days": 2}, "limits": {"instances": 3}});
        assert_ne!(
            aws_config_fingerprint(&table),
            aws_config_fingerprint(&other)
        );
        // A malformed doctor table fails the configuration, naming the key.
        let err = aws_ec2_config_from(&serde_json::json!({"reaper": {"bogus": 1}}), None)
            .expect_err("an unknown key is refused")
            .to_string();
        assert!(err.contains("cloud.aws.reaper.bogus"), "{err}");
    }
}
