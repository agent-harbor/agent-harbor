// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cloud aws doctor`: the AWS account checked against the contract
//! (`specs/Cloud-VM-AWS-Account-Contract.md` AWC-AREQ6 and "The doctor";
//! `specs/CLI/cloud.md`). The checks live in `ah_cloud_vm::aws_doctor`; this
//! module reads the host's configuration, builds the adapter the host
//! launches through and the operator's own identity, runs the doctor, stores
//! the result for the launch gate and prints it.
#![allow(clippy::disallowed_methods)] // CLI is allowed to print to stdout/stderr

use anyhow::{Context as _, Result};
use clap::{Args, Subcommand};

use ah_cloud_vm::aws_doctor::{Auditor, CanaryOptions, DoctorParameters, DoctorRun, run_doctor};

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
    pub fn config(&self) -> Result<ah_cloud_vm::aws::AwsEc2Config> {
        let mut config = crate::agent::cloud_vm_session_launcher::aws_ec2_config_from_host()?;
        config.doctor_override =
            ah_cloud_vm::aws_doctor_gate::DoctorOverride::new(self.aws_doctor_override.clone());
        Ok(config)
    }
}

/// `ah cloud aws`.
#[derive(Args, Debug, Clone)]
pub struct AwsArgs {
    #[command(subcommand)]
    pub command: AwsCommands,
}

/// `ah cloud aws <command>`.
#[derive(Subcommand, Debug, Clone)]
pub enum AwsCommands {
    /// Check the account against the contract: one read-only check per
    /// requirement, the computed bound, and optionally the canary. Exits 0
    /// when every check passes, 1 when one fails, 2 when the doctor cannot
    /// run. The result is stored for the launch gate.
    Doctor(DoctorArgs),
}

/// `ah cloud aws doctor`.
#[derive(Args, Debug, Clone)]
pub struct DoctorArgs {
    /// Print the report as JSON.
    #[arg(long)]
    pub json: bool,
    /// Also run the canary: the smallest allowed instance with a 15-minute
    /// deadline and every layer of a contract launch (the guest's dead-man
    /// included), torn down by the doctor and verified gone (costs cents;
    /// runs only when every other check passed).
    #[arg(long)]
    pub canary: bool,
}

/// Run `ah cloud aws <command>`; `json` is the global `--json`.
pub async fn run(args: AwsArgs, json: bool) -> Result<()> {
    match args.command {
        AwsCommands::Doctor(args) => {
            let json = json || args.json;
            // The adapter's HTTP client is blocking: it is built, used and
            // dropped off the async runtime.
            let outcome = tokio::task::spawn_blocking(move || doctor(args.canary))
                .await
                .context("the doctor's thread")?;
            let (report, stored) = match outcome {
                Ok(x) => x,
                Err(e) => {
                    eprintln!("ah cloud aws doctor could not run: {e:#}");
                    std::process::exit(2);
                }
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", report.render_text());
                match &stored {
                    Ok(path) => println!("result stored in {}", path.display()),
                    Err(e) => println!("the result could not be stored: {e}"),
                }
            }
            if let Err(e) = stored {
                eprintln!(
                    "the doctor's result was not stored, so the launch gate cannot use it: {e}"
                );
                std::process::exit(2);
            }
            if !report.passed {
                std::process::exit(1);
            }
            Ok(())
        }
    }
}

/// Run the doctor on the host's configuration and store its result.
fn doctor(
    canary: bool,
) -> Result<(
    ah_cloud_vm::aws_doctor::DoctorReport,
    Result<std::path::PathBuf, String>,
)> {
    let host = crate::config::load_host_config()
        .context("the host configuration")?
        .resolved_json;
    let table = host.pointer("/cloud/aws").cloned().unwrap_or(serde_json::Value::Null);
    let params = DoctorParameters::from_config_table(&table)
        .map_err(|e| anyhow::anyhow!("invalid AWS doctor configuration: {e}"))?;
    let config = crate::agent::cloud_vm_session_launcher::aws_ec2_config_from_host()?;
    let adapter = crate::agent::cloud_vm_session_launcher::aws_ec2_orchestrator(config)?;
    let auditor = Auditor::from_process().map_err(|e| anyhow::anyhow!(e))?;
    let fingerprint = crate::agent::cloud_vm_session_launcher::aws_config_fingerprint(&table);
    let report = run_doctor(&DoctorRun {
        adapter: &adapter,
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

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    #[derive(clap::Parser)]
    struct Cli {
        #[command(subcommand)]
        command: Top,
    }

    #[derive(clap::Subcommand)]
    enum Top {
        Cloud {
            #[command(subcommand)]
            subcommand: crate::cloud::commands::CloudCommands,
        },
    }

    #[test]
    fn aws_doctor_parses_its_flags() {
        let cli =
            Cli::try_parse_from(["ah", "cloud", "aws", "doctor", "--json", "--canary"]).unwrap();
        let Top::Cloud { subcommand } = cli.command;
        let crate::cloud::commands::CloudCommands::Aws(super::AwsArgs {
            command: super::AwsCommands::Doctor(doctor),
        }) = subcommand
        else {
            panic!("`ah cloud aws doctor` parses as the AWS doctor");
        };
        assert!(doctor.json && doctor.canary);
    }

    #[test]
    fn aws_start_flag_names_the_overridden_reasons() {
        #[derive(clap::Parser)]
        struct Start {
            #[command(flatten)]
            aws: super::AwsStartFlags,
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
        assert_eq!(gate.max_age, std::time::Duration::from_secs(2 * 86_400));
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
