// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cloud aws audit` and `ah cloud aws reap [--run <id>|--all-expired]`
//! (`specs/CLI/cloud-aws.md`; `specs/Cloud-VM-AWS-Account-Contract.md`,
//! AWC-AREQ5 "Audit" and AWC-AREQ7; AWP3).
//!
//! A thin front end: the adapter is built as a launch builds it
//! ([`crate::agent::cloud_vm_session_launcher::aws_ec2_orchestrator`] over the
//! host's `[cloud.aws]`), so the same credential source mints the sessions,
//! and the work is [`ah_cloud_vm::aws::AwsEc2Orchestrator::audit`] and
//! [`ah_cloud_vm::aws::AwsEc2Orchestrator::reap`]. The adapter makes
//! blocking HTTP calls, so everything runs on a blocking thread.
//!
//! Exit status: 0 when the command did all it was asked (a reap's deferred
//! deletes included: a later reap retries them); 14 (`aws_incomplete`) when
//! it printed its report but a region or the ledgers could not be read, or a
//! delete failed; 5 (`aws`) when nothing could start (configuration,
//! credentials); 2 for usage.

use std::time::Duration;

use ah_cloud_vm::aws_audit::{
    AuditPolicy, AuditReport, AuditedResource, ReapOptions, ReapReport, ReapScope,
};
use clap::{Args, Subcommand};

use super::commands::CloudCommandFailed;
use crate::rest_cli::{write_stderr_line, write_stdout_line};

/// `ah cloud aws` subcommands.
#[derive(Subcommand, Clone, Debug)]
pub enum AwsCommands {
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
        Outcome::Audit(report) => (render_audit(report, json), report.complete()),
        Outcome::Reap(report) => (render_reap(report, json), report.succeeded()),
    };
    write_stdout_line(text.map_err(|e| fail("output", format!("{e:#}")))?)
        .map_err(|e| fail("output", format!("{e:#}")))?;
    if complete {
        return Ok(());
    }
    let mut failed = fail(
        "aws_incomplete",
        match outcome {
            Outcome::Audit(_) => "the audit could not read every region or ledger".to_string(),
            Outcome::Reap(_) => {
                "the reap could not read every region, or a delete failed".to_string()
            }
        },
    );
    failed.answered = true;
    Err(failed)
}

enum Outcome {
    Audit(AuditReport),
    Reap(ReapReport),
}

fn run_blocking(command: AwsCommands) -> anyhow::Result<Outcome> {
    use crate::agent::cloud_vm_session_launcher::{aws_ec2_config_from_host, aws_ec2_orchestrator};
    let adapter = aws_ec2_orchestrator(aws_ec2_config_from_host()?)?;
    adapter.log_credential_source(None);
    let now = chrono::Utc::now();
    Ok(match command {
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
}
