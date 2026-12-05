// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah capabilities`: the capability registry, the capability policy and who
//! settled each approval request, read from the command line
//! (`specs/Interactive-Login-Requests.md` APR-AREQ7 to APR-AREQ11).
//!
//! The command only reads. No subcommand changes a policy: a change needs the
//! person credential of APR-AREQ6, a review of every effect it changes and,
//! for a `spend` or `binding` capability made unattended, the person's
//! confirmation, which the WebUI page (Settings → Capability policy) asks for
//! (APR-AREQ10, APR-AREQ11). Every answer is the server's: the command
//! renders, it never resolves an effect itself.
//!
//! - `ah capabilities list [--family F] [--class K] [--workspace W] [--json]`
//!   (`GET /api/v1/capabilities`)
//! - `ah capabilities policy show [--scope org|workspace] [--workspace ID] [--json]`
//!   (`GET /api/v1/capability-policy` and `GET /api/v1/capabilities?workspace=`)
//! - `ah capabilities requests [--session S] [--status S] [--json]`
//!   (`GET /api/v1/approval-requests`, with who settled each)

use anyhow::{Context, Result};
use clap::{Args, Subcommand, ValueEnum};

use ah_rest_api_contract::{
    ApprovalRequest, ApprovalRequestList, CapabilityPolicy, CapabilitySummary, ContextEffect,
    OperationEffect, PolicyEntry,
};

use crate::rest_cli::{RestTargetArgs, print_json, write_stdout_line};

/// Where `ah capabilities` points a person to change a policy.
pub const CHANGE_POLICY_HINT: &str =
    "A capability policy is changed in the WebUI: Settings → Capability policy.";

/// `ah capabilities`.
#[derive(Debug, Clone, Args)]
pub struct CapabilitiesArgs {
    #[command(subcommand)]
    pub command: CapabilitiesCommands,
}

/// The subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum CapabilitiesCommands {
    /// List the capability registry: name, family, class, bundle, the
    /// capability it refines, its default cancel window and the limits that
    /// apply; with --workspace, each capability's effect per context and its
    /// source
    List(ListArgs),
    /// Read the capability policy
    Policy {
        #[command(subcommand)]
        command: PolicyCommands,
    },
    /// List approval requests with who settled each: `person`, `grant:<id>`
    /// or `policy:<id>@<revision>`
    Requests(RequestsArgs),
}

/// `ah capabilities policy`.
#[derive(Debug, Clone, Subcommand)]
pub enum PolicyCommands {
    /// Show the preset, the entries, the organization cap and each
    /// capability's effect with its source. Read only: a policy is changed
    /// in the WebUI
    Show(ShowArgs),
}

/// `ah capabilities list`.
#[derive(Debug, Clone, Args)]
pub struct ListArgs {
    #[command(flatten)]
    pub target: RestTargetArgs,
    /// Only this family (`step`, or a connector family such as `cms`)
    #[arg(long)]
    pub family: Option<String>,
    /// Only this class (read, local, draft, record, outward, spend, binding)
    #[arg(long)]
    pub class: Option<String>,
    /// Show each capability's effect under this workspace's policy
    /// (`ws_<ULID>`, or `default` for the tenant default)
    #[arg(long)]
    pub workspace: Option<String>,
    /// Print the server's JSON
    #[arg(long)]
    pub json: bool,
}

/// Which policy `ah capabilities policy show` shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ScopeArg {
    /// The organization's policy: its cap.
    Org,
    /// A workspace's policy (the tenant default without --workspace).
    Workspace,
}

/// `ah capabilities policy show`.
#[derive(Debug, Clone, Args)]
pub struct ShowArgs {
    #[command(flatten)]
    pub target: RestTargetArgs,
    /// Which policy (default: workspace)
    #[arg(long, value_enum, default_value = "workspace")]
    pub scope: ScopeArg,
    /// The workspace (`ws_<ULID>`); absent: the tenant default
    #[arg(long)]
    pub workspace: Option<String>,
    /// Print the server's JSON
    #[arg(long)]
    pub json: bool,
}

/// `ah capabilities requests`.
#[derive(Debug, Clone, Args)]
pub struct RequestsArgs {
    #[command(flatten)]
    pub target: RestTargetArgs,
    /// Only this session's requests
    #[arg(long)]
    pub session: Option<String>,
    /// Only requests in this status (Pending, Completed, Expired, Withdrawn)
    #[arg(long)]
    pub status: Option<String>,
    /// Print the server's JSON
    #[arg(long)]
    pub json: bool,
}

/// A query string from `pairs`, each value percent-encoded.
fn query(pairs: &[(&str, Option<&str>)]) -> String {
    let parts: Vec<String> = pairs
        .iter()
        .filter_map(|(name, value)| {
            value
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(|value| format!("{name}={}", urlencoding::encode(value)))
        })
        .collect();
    if parts.is_empty() {
        String::new()
    } else {
        format!("?{}", parts.join("&"))
    }
}

impl CapabilitiesArgs {
    /// Run the command.
    pub async fn run(self, config: &crate::config::Config) -> Result<()> {
        match self.command {
            CapabilitiesCommands::List(args) => {
                let target = args.target.client_or_local_daemon(config)?;
                let path = format!(
                    "/api/v1/capabilities{}",
                    query(&[
                        ("workspace", args.workspace.as_deref()),
                        ("family", args.family.as_deref()),
                        ("class", args.class.as_deref()),
                    ])
                );
                let list: Vec<CapabilitySummary> =
                    target.get_json(&path).await.context("failed to list the capabilities")?;
                if args.json {
                    return print_json(&list);
                }
                for line in render_registry(&list) {
                    write_stdout_line(line)?;
                }
                Ok(())
            }
            CapabilitiesCommands::Policy {
                command: PolicyCommands::Show(args),
            } => {
                let target = args.target.client_or_local_daemon(config)?;
                let workspace = match args.scope {
                    ScopeArg::Org => None,
                    ScopeArg::Workspace => args.workspace.clone(),
                };
                let path = format!(
                    "/api/v1/capability-policy{}",
                    query(&[("workspace", workspace.as_deref())])
                );
                let both: Vec<CapabilityPolicy> =
                    target.get_json(&path).await.context("failed to read the capability policy")?;
                let wanted = match args.scope {
                    ScopeArg::Org => both.into_iter().next(),
                    ScopeArg::Workspace => both.into_iter().nth(1),
                }
                .context("the server answered no policy of that scope")?;
                let effects_path = format!(
                    "/api/v1/capabilities{}",
                    query(&[("workspace", Some(workspace.as_deref().unwrap_or("default")))])
                );
                let effects: Vec<CapabilitySummary> = target
                    .get_json(&effects_path)
                    .await
                    .context("failed to read the effective effects")?;
                if args.json {
                    return print_json(&serde_json::json!({
                        "policy": wanted,
                        "capabilities": effects,
                    }));
                }
                for line in render_policy(&wanted, &effects) {
                    write_stdout_line(line)?;
                }
                Ok(())
            }
            CapabilitiesCommands::Requests(args) => {
                let target = args.target.client_or_local_daemon(config)?;
                let path = format!(
                    "/api/v1/approval-requests{}",
                    query(&[
                        ("sessionId", args.session.as_deref()),
                        ("status", args.status.as_deref()),
                    ])
                );
                let list: ApprovalRequestList =
                    target.get_json(&path).await.context("failed to list approval requests")?;
                if args.json {
                    return print_json(&list);
                }
                for line in render_requests(&list.items) {
                    write_stdout_line(line)?;
                }
                Ok(())
            }
        }
    }
}

fn effect_text(effect: &ContextEffect) -> String {
    format!("{} ({})", effect.effect, effect.source)
}

fn operation_line(row: &OperationEffect) -> String {
    let name = match &row.tier {
        Some(tier) => format!("{} [{tier}]", row.capability),
        None => row.capability.clone(),
    };
    let mut line = format!("  {name:<34} session: {}", effect_text(&row.session));
    if let Some(trigger) = &row.trigger {
        line.push_str(&format!("; trigger: {}", effect_text(trigger)));
    }
    line
}

/// The registry, one capability per line, with its effects when the server
/// resolved them.
pub fn render_registry(list: &[CapabilitySummary]) -> Vec<String> {
    if list.is_empty() {
        return vec!["No capability matches.".to_string()];
    }
    let mut out = vec![format!(
        "{:<34} {:<9} {:<8} {:<20} {:>7}  {}",
        "CAPABILITY", "FAMILY", "CLASS", "BUNDLE", "WINDOW", "LIMITS"
    )];
    for summary in list {
        let entry = &summary.entry;
        let limits: Vec<&str> = entry.limit_fields.iter().map(|field| field.as_str()).collect();
        let mut name = entry.name.clone();
        if let Some(parent) = &entry.refines {
            name.push_str(&format!(" < {parent}"));
        }
        out.push(format!(
            "{name:<34} {:<9} {:<8} {:<20} {:>6}s  {}",
            entry.family,
            entry.class.as_str(),
            entry.bundle.as_str(),
            entry.default_cancel_window_seconds,
            if limits.is_empty() {
                "-".to_string()
            } else {
                limits.join(",")
            }
        ));
        for row in &summary.effects {
            out.push(operation_line(row));
        }
    }
    out
}

fn entry_value(entry: &PolicyEntry) -> String {
    let setting = &entry.setting;
    let mut parts = Vec::new();
    if let Some(effect) = setting.effect {
        parts.push(effect.to_string());
    }
    if let Some(effect) = setting.session {
        parts.push(format!("session={effect}"));
    }
    if let Some(effect) = setting.trigger {
        parts.push(format!("trigger={effect}"));
    }
    if let Some(limits) = &entry.limits {
        if let Some(max) = limits.max_per_step_minor {
            parts.push(format!(
                "per-step ≤ {max} {}",
                limits.currency.as_deref().unwrap_or("")
            ));
        }
        if let Some(period) = limits.period_cap {
            parts.push(format!(
                "≤ {} {} per {} s",
                period.max_minor,
                limits.currency.as_deref().unwrap_or(""),
                period.window_seconds
            ));
        }
        for (label, values) in [
            ("counterparties", &limits.counterparties),
            ("sites", &limits.sites),
            ("templates", &limits.templates),
        ] {
            if !values.is_empty() {
                parts.push(format!("{label}: {}", values.join(", ")));
            }
        }
    } else if setting.effect == Some(ah_rest_api_contract::Effect::Unattended)
        || setting.session == Some(ah_rest_api_contract::Effect::Unattended)
    {
        parts.push("no limits".to_string());
    }
    if let Some(window) = entry.cancel_window_seconds {
        parts.push(format!("cancel window {window} s"));
    }
    // An entry keyed by a capability set (`specs/Department-SaaS-Connectors.md`
    // § "Capability sets"): the members it excludes, and how many operations
    // it admits (the members it has not admitted are listed under the
    // entries, from the server's listing).
    if let Some(exclude) = entry.exclude.as_ref().filter(|exclude| !exclude.is_empty()) {
        parts.push(format!("excludes {}", exclude.join(", ")));
    }
    if let Some(admitted) = &entry.admitted {
        parts.push(format!("admits {} operation(s)", admitted.len()));
    }
    parts.join("; ")
}

/// One policy, its entries and the effect of each capability with its source.
pub fn render_policy(policy: &CapabilityPolicy, effects: &[CapabilitySummary]) -> Vec<String> {
    let mut out = Vec::new();
    let title = match (&policy.scope, &policy.workspace, policy.inherited) {
        (ah_rest_api_contract::PolicyScope::Org, _, _) => "Organization policy".to_string(),
        (_, Some(uid), false) => format!("Workspace policy of {uid}"),
        (_, Some(uid), true) => {
            format!("Workspace {uid} has no policy of its own; it uses the tenant default")
        }
        (_, None, _) => "Tenant default workspace policy".to_string(),
    };
    out.push(format!("{title} (revision {})", policy.revision));
    if policy.scope == ah_rest_api_contract::PolicyScope::Workspace {
        out.push(format!("Preset: {}", policy.policy.preset.as_str()));
        if policy.policy.effects.is_empty() {
            out.push("Entries: none".to_string());
        } else {
            out.push("Entries:".to_string());
            for (key, entry) in &policy.policy.effects {
                out.push(format!("  {key:<28} {}", entry_value(entry)));
            }
            // A set's members its entry does not admit: the entry can only
            // make them stricter until a person admits them in the WebUI.
            for summary in effects.iter().filter(|summary| !summary.not_admitted.is_empty()) {
                out.push(format!(
                    "  {:<28} not admitted: {}",
                    summary.entry.name,
                    summary.not_admitted.join(", ")
                ));
            }
        }
        if !policy.policy.defaults.is_empty() {
            out.push("Defaults of every session:".to_string());
            for spec in &policy.policy.defaults {
                out.push(format!(
                    "  {}{}",
                    spec.capability.name(),
                    if spec.deny { " (denied)" } else { "" }
                ));
            }
        }
    } else if policy.policy.cap.is_empty() {
        out.push("Cap: none".to_string());
    } else {
        out.push("Cap:".to_string());
        for (key, cap) in &policy.policy.cap {
            let setting = &cap.setting;
            let mut parts = Vec::new();
            if let Some(effect) = setting.effect {
                parts.push(format!("at most {effect}"));
            }
            if let Some(effect) = setting.session {
                parts.push(format!("session at most {effect}"));
            }
            if let Some(effect) = setting.trigger {
                parts.push(format!("trigger at most {effect}"));
            }
            if let Some(window) = cap.min_cancel_window_seconds {
                parts.push(format!("cancel window ≥ {window} s"));
            }
            out.push(format!("  {key:<28} {}", parts.join("; ")));
        }
    }
    out.push("Effects:".to_string());
    for summary in effects {
        for row in &summary.effects {
            out.push(operation_line(row));
        }
    }
    out.push(CHANGE_POLICY_HINT.to_string());
    out
}

/// Approval requests, one per line, with who settled each.
pub fn render_requests(items: &[ApprovalRequest]) -> Vec<String> {
    if items.is_empty() {
        return vec!["No approval requests.".to_string()];
    }
    let mut out = vec![format!(
        "{:<8} {:<10} {:<20} {:<28} {}",
        "ID", "STATUS", "CATEGORY", "SETTLED BY", "STEP"
    )];
    for request in items {
        let settled = match (
            &request.settled_by,
            &request.pending_policy,
            &request.pending_grant,
        ) {
            (Some(by), _, _) => by.clone(),
            (None, Some(pending), _) => format!("policy (runs {}, cancellable)", pending.runs_at),
            (None, None, Some(pending)) => format!(
                "grant:{} (runs {}, cancellable)",
                pending.grant_id, pending.runs_at
            ),
            (None, None, None) => "-".to_string(),
        };
        let status = format!("{:?}", request.status);
        out.push(format!(
            "{:<8} {:<10} {:<20} {:<28} {}",
            request.id, status, request.category, settled, request.step.summary
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::{
        CapabilityPolicyBody, CapabilityRegistry, Preset, effective_effects,
    };

    #[test]
    fn the_policy_view_names_each_effect_and_its_source_and_points_to_the_webui() {
        let registry = CapabilityRegistry::steps();
        let mut body = CapabilityPolicyBody {
            preset: Preset::Standard,
            ..Default::default()
        };
        body.effects.insert(
            "message_new".to_string(),
            PolicyEntry::effect(ah_rest_api_contract::Effect::Unattended),
        );
        let rows = effective_effects(
            &registry,
            ah_rest_api_contract::PolicyRef {
                preset: body.preset,
                effects: &body.effects,
            },
            &[],
        );
        let summaries: Vec<CapabilitySummary> = registry
            .entries()
            .map(|entry| CapabilitySummary {
                entry: entry.clone(),
                effects: rows.iter().filter(|row| row.capability == entry.name).cloned().collect(),
                exclude: Vec::new(),
                not_admitted: Vec::new(),
            })
            .collect();
        let policy = CapabilityPolicy {
            scope: ah_rest_api_contract::PolicyScope::Workspace,
            workspace: None,
            inherited: false,
            revision: 3,
            policy: body,
            audit: Vec::new(),
        };
        let text = render_policy(&policy, &summaries).join("\n");
        assert!(text.contains("revision 3"), "{text}");
        assert!(text.contains("Preset: standard"), "{text}");
        assert!(
            text.contains("message_new") && text.contains("no limits"),
            "{text}"
        );
        assert!(
            text.contains("session: unattended (entry message_new)"),
            "{text}"
        );
        assert!(
            text.contains("pay") && text.contains("approval (default)"),
            "{text}"
        );
        assert!(text.ends_with(CHANGE_POLICY_HINT), "{text}");
        let registry_text = render_registry(&summaries).join("\n");
        assert!(registry_text.contains("pay") && registry_text.contains("spend.approve"));
    }

    /// The registry listing shows the connector capabilities beside the step
    /// capabilities, with one effect line per tier of each operation, when
    /// the server's registry holds them: every top-level capability, and
    /// beneath it the connector and tool capabilities of the installed
    /// connectors, a tool capability carrying the effect of its calls
    /// (`specs/Department-SaaS-Connectors.md` § "Capability sets"). The
    /// registry is built by the function the server uses, over the built-in
    /// connector manifests (embedded, no fake).
    #[test]
    fn the_registry_listing_shows_connector_capabilities_per_tier() {
        let catalog =
            ah_extensions::builtin::BuiltinCatalog::discover(&ah_lib_loader::AhLib::embedded());
        let connectors: Vec<_> = catalog
            .entries()
            .filter(|entry| entry.manifest.has_category(ah_extensions::SAAS_CONNECTOR_CATEGORY))
            .map(|entry| &entry.manifest)
            .collect();
        let registry = ah_extensions::connector_capability::capability_set_registry(connectors)
            .expect("a valid registry");
        let empty = Default::default();
        let rows = effective_effects(
            &registry,
            ah_rest_api_contract::PolicyRef {
                preset: Preset::Standard,
                effects: &empty,
            },
            &[],
        );
        let summaries: Vec<CapabilitySummary> = registry
            .entries()
            .map(|entry| CapabilitySummary {
                entry: entry.clone(),
                effects: rows.iter().filter(|row| row.capability == entry.name).cloned().collect(),
                exclude: Vec::new(),
                not_admitted: Vec::new(),
            })
            .collect();
        let lines = render_registry(&summaries);
        let text = lines.join("\n");
        // A Xero read runs in the session, a QuickBooks read is write-gated;
        // each is the tool capability of `ledger.read` for its tool.
        assert!(
            text.contains("ledger.read.xero_accounting.xero_invoices_list [read_only]"),
            "{text}"
        );
        assert!(
            text.contains(
                "ledger.read.quickbooks_accounting.quickbooks_accounts_list [write_gated]"
            ),
            "{text}"
        );
        // The sets are listed, with no effect line of their own.
        for set in ["ledger.read", "ledger.read.xero_accounting"] {
            assert!(
                lines.iter().any(|line| line.starts_with(&format!("{set} "))),
                "{set}: {text}"
            );
            assert!(
                !text.contains(&format!("  {set} [")),
                "{set} has no operation of its own: {text}"
            );
        }
        assert!(text.contains("docs.suggest.legal < docs.suggest"), "{text}");
        let header_family = lines[0].find("FAMILY").expect("a header");
        let analytics = lines
            .iter()
            .find(|line| line.starts_with("analytics.read "))
            .expect("analytics.read is listed");
        assert_eq!(
            analytics.find("analytics "),
            Some(header_family),
            "{analytics}"
        );
        assert!(analytics.contains("publication.approve"), "{analytics}");
        assert!(text.contains("pay"), "{text}");
    }

    #[test]
    fn requests_show_who_settled_each() {
        let request = |settled_by: Option<&str>| ApprovalRequest {
            id: "7".to_string(),
            status: ah_rest_api_contract::LoginStatus::Completed,
            category: "publication.approve".to_string(),
            step: ah_rest_api_contract::ApprovalStep {
                kind: ah_rest_api_contract::ApprovalStepKind::Message,
                summary: "a quote request".to_string(),
                counterparty: None,
                template: None,
                template_fields: None,
                rendered_from_template: false,
                text: None,
                details: Vec::new(),
                site: None,
                amount_minor: None,
                currency: None,
            },
            evidence: Vec::new(),
            task_id: None,
            session_id: None,
            requested_by: None,
            surface: None,
            created_at: String::new(),
            completed_at: None,
            expires_at: None,
            decision: None,
            covered_by: None,
            also_covered_by: Vec::new(),
            pending_grant: None,
            pending_policy: None,
            settled_by: settled_by.map(str::to_string),
            policy_revision: None,
            audit: Vec::new(),
            links: ah_rest_api_contract::ApprovalRequestLinks {
                self_link: String::new(),
                decision: String::new(),
                withdraw: String::new(),
            },
        };
        let lines = render_requests(&[
            request(Some("person")),
            request(Some("grant:12")),
            request(Some("policy:4@9")),
        ])
        .join("\n");
        for label in ["person", "grant:12", "policy:4@9"] {
            assert!(lines.contains(label), "{lines}");
        }
    }
}
