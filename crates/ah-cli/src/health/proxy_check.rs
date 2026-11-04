// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `proxy-trust` check of the registry (GA8; `specs/CLI/repo.md` § "Check
//! registry and issues", "The registry entries").
//!
//! It wraps the proxy trust collector that `ah health` has always run. Its
//! problems become findings, one per CA, that name `ah health fix-proxy-trust`.
//! The collector's result is shared with the legacy `proxy_trust` section, so
//! a run collects once.

use async_trait::async_trait;

use super::checks::{
    CheckReport, CheckStatus, Finding, FixRef, HealthCheck, HealthContext, Severity,
};
use super::proxy_trust::CaRole;

/// The proxy trust check (`--checks proxy-trust`).
pub struct ProxyTrustCheck;

/// The kebab-case name of a CA role, as the JSON names it.
fn role_name(role: CaRole) -> &'static str {
    match role {
        CaRole::Local => "local",
        CaRole::Remote => "remote",
        CaRole::ServeRemote => "serve-remote",
    }
}

#[async_trait]
impl HealthCheck for ProxyTrustCheck {
    fn id(&self) -> &'static str {
        "proxy-trust"
    }

    async fn run(&self, ctx: &HealthContext) -> CheckReport {
        match ctx.proxy_trust() {
            Ok(checks) => {
                let findings: Vec<Finding> = checks
                    .iter()
                    .filter(|check| !check.passes())
                    .map(|check| Finding {
                        id: format!("proxy-trust.{}", role_name(check.ca)),
                        severity: Severity::Warning,
                        summary: format!(
                            "Proxy trust for the {} CA is not established.",
                            role_name(check.ca)
                        ),
                        detail: Some(check.problems.join("; ")),
                        fix: Some(FixRef::health("fix-proxy-trust", true, true)),
                    })
                    .collect();
                CheckReport {
                    id: "proxy-trust",
                    status: if findings.is_empty() {
                        CheckStatus::Ok
                    } else {
                        CheckStatus::Warning
                    },
                    section: None,
                    findings,
                }
            }
            Err(error) => CheckReport {
                id: "proxy-trust",
                status: CheckStatus::Unknown,
                section: Some(serde_json::json!({ "error": error })),
                findings: Vec::new(),
            },
        }
    }
}
