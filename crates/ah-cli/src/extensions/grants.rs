// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah extensions grants`: an installed Extension's capability grants on a
//! server (`specs/Extensions.md` § Capability-bearing parts and grants;
//! `specs/REST-Service/API.md` § Extensions).
//!
//! The server keeps each organization's approvals in its owner grants record;
//! these verbs read and change them over the REST API, as an organization
//! owner or operator:
//!
//! - `list <NAME>`: each part, what it requests (intent forms included), what
//!   is approved, and its state;
//! - `approve <NAME> --part <TYPE>:<ID> [--capability <ACCESS>...]`: approve
//!   everything the part requests, or exactly the listed accesses (narrow);
//! - `deny <NAME> --part <TYPE>:<ID>`: approve nothing of the part;
//! - `revoke <NAME> --part <TYPE>:<ID> --capability <ACCESS>`: revoke one grant.
//!
//! An access is written `<capability>=<scope JSON>`, e.g.
//! `intent.session.open-popup={"kind":"intent-sessions","sessions":"viewed"}`,
//! the form `list` prints each request in.

use ah_domain_types::extra_capability::PartType;
use ah_rest_api_contract::{
    ExtensionApprovalsRequest, ExtensionGrantsResponse, ExtensionPartApproval, ExtensionPartGrant,
    ExtensionRevokeRequest,
};
use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use serde_json::Value;

use crate::config::ConfigResult;
use crate::rest_cli::{RestTargetArgs, encode_path_segment_path, print_json, write_stdout_line};

/// `ah extensions grants`.
#[derive(Debug, Clone, Args)]
pub struct GrantsArgs {
    #[command(flatten)]
    pub target: RestTargetArgs,

    #[command(subcommand)]
    pub command: GrantsCommand,
}

/// The verbs.
#[derive(Debug, Clone, Subcommand)]
pub enum GrantsCommand {
    /// Each part of an installed Extension: its requests, approval and state.
    List {
        /// The Extension's name.
        name: String,
    },
    /// Approve a part: everything it requests, or only the listed accesses.
    Approve {
        /// The Extension's name.
        name: String,
        /// The part, `<type>:<id>` (e.g. `ui-plugin:ci-status`).
        #[arg(long)]
        part: String,
        /// Approve only these accesses (repeatable); without it, everything
        /// the part requests.
        #[arg(long = "capability")]
        capabilities: Vec<String>,
    },
    /// Deny a part: approve nothing of it.
    Deny {
        /// The Extension's name.
        name: String,
        /// The part, `<type>:<id>`.
        #[arg(long)]
        part: String,
    },
    /// Revoke one grant of a part.
    Revoke {
        /// The Extension's name.
        name: String,
        /// The part, `<type>:<id>`.
        #[arg(long)]
        part: String,
        /// The access revoked.
        #[arg(long)]
        capability: String,
    },
}

fn parse_part(spec: &str) -> Result<(PartType, String)> {
    let (part_type, part_id) = spec
        .split_once(':')
        .with_context(|| format!("--part must be <type>:<id>, got '{spec}'"))?;
    let part_type: PartType = serde_json::from_value(Value::String(part_type.to_string()))
        .with_context(|| format!("unknown part type '{part_type}'"))?;
    if part_id.is_empty() {
        bail!("--part must name a part id after the type");
    }
    Ok((part_type, part_id.to_string()))
}

/// An access as the server takes it, from `<capability>=<scope JSON>`.
pub fn parse_access(spec: &str) -> Result<Value> {
    let (name, scope) = spec
        .split_once('=')
        .with_context(|| format!("an access is <capability>=<scope JSON>, got '{spec}'"))?;
    let scope: Value = serde_json::from_str(scope)
        .with_context(|| format!("the scope of '{name}' is not JSON: {scope}"))?;
    Ok(serde_json::json!({ "name": name, "scope": scope }))
}

/// An access as `list` prints it, in the form [`parse_access`] reads.
fn show_access(access: &Value) -> String {
    let name = access.get("name").and_then(Value::as_str).unwrap_or("?");
    match access.get("scope") {
        None => name.to_string(),
        Some(scope) => format!("{name}={scope}"),
    }
}

fn part_of<'a>(grants: &'a ExtensionGrantsResponse, spec: &str) -> Result<&'a ExtensionPartGrant> {
    let (part_type, part_id) = parse_part(spec)?;
    grants
        .parts
        .iter()
        .find(|part| part.part_type == part_type && part.part_id == part_id)
        .with_context(|| format!("'{}' has no part {spec}", grants.extension))
}

fn print_grants(grants: &ExtensionGrantsResponse) -> Result<()> {
    write_stdout_line(format!(
        "{} {} (revision {}, publisher {})",
        grants.extension, grants.version, grants.revision, grants.publisher
    ))?;
    for part in &grants.parts {
        let kind = serde_json::to_value(part.part_type)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        let plugin =
            part.plugin_id.as_ref().map(|id| format!(" (plugin {id})")).unwrap_or_default();
        write_stdout_line(format!(
            "  {kind}:{}{plugin}: {}",
            part.part_id,
            part.state.as_deref().unwrap_or("unknown")
        ))?;
        for access in &part.requested {
            let mark = if part.approved.contains(access) {
                "approved"
            } else {
                "not approved"
            };
            let required = if part.required.contains(access) {
                ", required"
            } else {
                ""
            };
            write_stdout_line(format!("    {} [{mark}{required}]", show_access(access)))?;
        }
    }
    Ok(())
}

impl GrantsArgs {
    /// Run the verb against the target server.
    pub async fn run(self, config: &ConfigResult, json: bool) -> Result<()> {
        let target = self.target.client_or_local_daemon(&config.config)?;
        let path = |name: &str, rest: &str| {
            format!(
                "/api/v1/extensions/{}/grants{rest}",
                encode_path_segment_path(name)
            )
        };
        let grants: ExtensionGrantsResponse = match self.command {
            GrantsCommand::List { name } => target.get_json(&path(&name, "")).await?,
            GrantsCommand::Approve {
                name,
                part,
                capabilities,
            } => {
                let current: ExtensionGrantsResponse = target.get_json(&path(&name, "")).await?;
                let found = part_of(&current, &part)?;
                let approved = if capabilities.is_empty() {
                    found.requested.clone()
                } else {
                    capabilities.iter().map(|spec| parse_access(spec)).collect::<Result<_>>()?
                };
                let body = ExtensionApprovalsRequest {
                    approvals: vec![ExtensionPartApproval {
                        part_type: found.part_type,
                        part_id: found.part_id.clone(),
                        approved,
                    }],
                };
                target.put_json(&path(&name, ""), &body).await?
            }
            GrantsCommand::Deny { name, part } => {
                let (part_type, part_id) = parse_part(&part)?;
                let body = ExtensionApprovalsRequest {
                    approvals: vec![ExtensionPartApproval {
                        part_type,
                        part_id,
                        approved: Vec::new(),
                    }],
                };
                target.put_json(&path(&name, ""), &body).await?
            }
            GrantsCommand::Revoke {
                name,
                part,
                capability,
            } => {
                let (part_type, part_id) = parse_part(&part)?;
                let body = ExtensionRevokeRequest {
                    part_type,
                    part_id,
                    access: parse_access(&capability)?,
                };
                target.post_json(&path(&name, "/revoke"), &body).await?
            }
        };
        if json {
            print_json(&grants)
        } else {
            print_grants(&grants)
        }
    }
}
