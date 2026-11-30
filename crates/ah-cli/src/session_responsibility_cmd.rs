// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah session responsibility bind|unbind|list` (`specs/Session-Handles.md`
//! SH-AREQ9, SH-AREQ10): the operator's bindings of responsibility labels to
//! handles on the hub, over `/api/v1/responsibilities`.
//!
//! A binding names a handle, not a session, so `responsibility:<label>`
//! names whichever session holds the handle now. `list` shows each binding's
//! live holder or, with none, what the hub knows of the last one; it never
//! shows an ended session as the holder.

use ah_domain_types::session_handle::{ResponsibilityLabel, SessionRef};
use ah_rest_api_contract::{ResponsibilityBindingList, ResponsibilityBindingView};
use anyhow::{Result, bail};
use clap::{Args, Subcommand};

use crate::config::Config;
use crate::rest_cli::{RestTargetArgs, print_json, write_stdout, write_stdout_line};
use crate::session_report::inert_text;

/// `ah session responsibility`.
#[derive(Args)]
pub struct SessionResponsibilityArgs {
    #[command(subcommand)]
    pub command: SessionResponsibilityCommands,
}

#[derive(Subcommand)]
pub enum SessionResponsibilityCommands {
    /// Bind a responsibility to a handle (SH-AREQ9).
    ///
    /// The binding follows the handle to each session that takes it over
    /// (`--replace`), so `responsibility:<LABEL>` always names the session
    /// that holds the handle now.
    Bind(BindArgs),
    /// Remove a responsibility's binding.
    Unbind(UnbindArgs),
    /// Bindings and their live holders, or the last one (SH-AREQ10).
    List(ListArgs),
}

#[derive(Args)]
pub struct BindArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The responsibility: a session name without `@`, such as `main-manager`.
    #[arg(value_name = "LABEL")]
    pub label: String,
    /// The full handle it is bound to, `<qualifier>:<name>`.
    #[arg(value_name = "HANDLE")]
    pub handle: String,
}

#[derive(Args)]
pub struct UnbindArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The responsibility.
    #[arg(value_name = "LABEL")]
    pub label: String,
}

#[derive(Args)]
pub struct ListArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
}

/// Refuse a label or handle the hub would refuse, before asking it.
fn check_label(label: &str) -> Result<()> {
    if let Err(error) = ResponsibilityLabel::parse(label) {
        bail!(
            "`{}` is not a responsibility label: {error}",
            inert_text(label)
        );
    }
    Ok(())
}

/// Run `ah session responsibility …`.
pub async fn run(config: &Config, json: bool, args: SessionResponsibilityArgs) -> Result<()> {
    match args.command {
        SessionResponsibilityCommands::Bind(args) => {
            check_label(&args.label)?;
            if !matches!(SessionRef::parse(&args.handle), SessionRef::Full { .. }) {
                bail!(
                    "`{}` is not a full handle: a responsibility is bound to a handle \
                     <qualifier>:<name>",
                    inert_text(&args.handle)
                );
            }
            let target = args.rest.client_or_observe_local_daemon(config).await?;
            let bound = target.rest_client().bind_responsibility(&args.label, &args.handle).await?;
            if json {
                print_json(&bound)
            } else {
                write_stdout_line(format!(
                    "Bound responsibility {} to {}",
                    inert_text(&bound.label),
                    inert_text(&bound.handle)
                ))?;
                write_stdout(format_binding_holder(&bound))
            }
        }
        SessionResponsibilityCommands::Unbind(args) => {
            check_label(&args.label)?;
            let target = args.rest.client_or_observe_local_daemon(config).await?;
            target.rest_client().unbind_responsibility(&args.label).await?;
            if json {
                print_json(&serde_json::json!({ "label": args.label, "unbound": true }))
            } else {
                write_stdout_line(format!(
                    "Unbound responsibility {}",
                    inert_text(&args.label)
                ))
            }
        }
        SessionResponsibilityCommands::List(args) => {
            let target = args.rest.client_or_observe_local_daemon(config).await?;
            let list = target.rest_client().list_responsibilities().await?;
            if json {
                print_json(&list)
            } else {
                write_stdout(format_binding_list(&list))
            }
        }
    }
}

/// The holder line(s) of one binding (SH-AREQ10): its live holder, or `no
/// live holder` with the last holder's handle and id, when it ended, and
/// that no newer session has registered with the handle since.
fn format_binding_holder(binding: &ResponsibilityBindingView) -> String {
    match (&binding.holder, &binding.last_holder) {
        (Some(holder), _) => format!(
            "  holder: {} ({})\n",
            inert_text(&holder.handle.display),
            inert_text(&holder.id)
        ),
        (None, Some(last)) => format!(
            "  holder: no live holder; last held by {} ({}), ended {}; no newer session has \
             registered with {} since\n",
            inert_text(&last.handle.display),
            inert_text(&last.id),
            last.ended_at
                .as_deref()
                .map(inert_text)
                .unwrap_or_else(|| "at an unrecorded time".into()),
            inert_text(&binding.handle),
        ),
        (None, None) => format!(
            "  holder: no live holder; no session has registered with {}\n",
            inert_text(&binding.handle)
        ),
    }
}

/// `ah session responsibility list`'s text: one block per binding, its
/// label, handle and source, then its holder.
pub fn format_binding_list(list: &ResponsibilityBindingList) -> String {
    if list.bindings.is_empty() {
        return "No responsibilities are bound.\n".to_string();
    }
    let mut out = String::new();
    for binding in &list.bindings {
        out.push_str(&format!(
            "{} -> {}{}\n",
            inert_text(&binding.label),
            inert_text(&binding.handle),
            if binding.source == "configuration" {
                " (configuration)"
            } else {
                ""
            }
        ));
        out.push_str(&format_binding_holder(binding));
    }
    out
}
