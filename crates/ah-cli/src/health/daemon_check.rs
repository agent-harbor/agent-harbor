// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `daemon` check of the registry (GA8, HLTH-AREQ1; `specs/CLI/repo.md` §
//! "Check registry and issues").
//!
//! It compares the build the daemon's PID file records with this `ah` (the
//! build channel and checkout id, H9) and reports a daemon that is not running.
//! It reads the PID file and nothing else: it connects to no socket, so a hung
//! or foreign daemon cannot hang the check, and it starts nothing.

use ah_domain_types::BuildIdentity;
use async_trait::async_trait;

use super::checks::{
    CheckReport, CheckStatus, Finding, FixRef, HealthCheck, HealthContext, Severity,
};
use super::daemon_resources;

/// The daemon check (`--checks daemon`).
pub struct DaemonCheck;

#[async_trait]
impl HealthCheck for DaemonCheck {
    fn id(&self) -> &'static str {
        "daemon"
    }

    async fn run(&self, ctx: &HealthContext) -> CheckReport {
        let mut findings = Vec::new();
        let running = ah_server::pidfile::daemon_instance_running(&ctx.pid_file);
        if !running {
            // The desktop check reports the same condition for a host with
            // desktop grants; the report merges repeated ids.
            if ctx.grants.applicable() {
                findings.push(Finding {
                    id: "daemon.not-running".to_string(),
                    severity: Severity::Warning,
                    summary: "The Agent Harbor daemon is not running, so the desktop grants cannot be read.".to_string(),
                    detail: Some("Run `ah health fix-daemon` to start it.".to_string()),
                    fix: Some(FixRef::health("fix-daemon", true, false)),
                });
            }
        } else {
            match ah_server::pidfile::read_pid_file_opt(&ctx.pid_file) {
                Ok(file) => {
                    // Descriptor / UDP-socket pressure: reads /proc only (Linux), so a
                    // wedged daemon cannot hang it; elsewhere it reads nothing.
                    if let Some(pid) = file.as_ref().map(|file| file.pid) {
                        let proc_root = std::path::Path::new("/proc");
                        if let Some(resources) =
                            daemon_resources::read_daemon_resources(proc_root, pid)
                        {
                            findings.extend(daemon_resources::findings(
                                pid,
                                &resources,
                                daemon_resources::read_host_udp(proc_root, pid).as_ref(),
                            ));
                        }
                    }
                    let daemon = file.and_then(|file| file.build);
                    let client = BuildIdentity::current();
                    if let Some(detail) = ah_server::client::describe_build_identity_mismatch(
                        daemon.as_ref(),
                        &client,
                    ) {
                        findings.push(Finding {
                            id: "daemon.build-mismatch".to_string(),
                            severity: Severity::Warning,
                            summary:
                                "The running Agent Harbor daemon is another build than this one."
                                    .to_string(),
                            detail: Some(detail),
                            fix: Some(FixRef::health("fix-daemon", true, false)),
                        });
                    }
                }
                Err(error) => {
                    return CheckReport {
                        id: "daemon",
                        status: CheckStatus::Unknown,
                        section: None,
                        findings: vec![Finding {
                            id: "daemon.pid-file-unreadable".to_string(),
                            severity: Severity::Warning,
                            summary: "The Agent Harbor daemon's PID file cannot be read."
                                .to_string(),
                            detail: Some(format!("{error:#}")),
                            fix: None,
                        }],
                    };
                }
            }
        }
        let status = if findings.is_empty() {
            CheckStatus::Ok
        } else {
            CheckStatus::Warning
        };
        CheckReport {
            id: "daemon",
            status,
            section: None,
            findings,
        }
    }
}
