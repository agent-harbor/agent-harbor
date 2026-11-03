// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah grants` — list and revoke third-party (BYOS) grants from your own
//! account, **independently of the site** (TPWI **M10**, deliverable 1).
//!
//! # Why this command exists and why it is thin
//!
//! Spec lines 285-289 of `platform/specs/Third-Party-Web-Integration.md`:
//!
//! > Grants are **revocable** at any time from the user's Agent Harbor account
//! > (`ah` / platform UI), **independently of the site**.
//!
//! That independence is the whole point. Every other control in the BYOS
//! campaign bounds what a third-party site may do *while the user still
//! consents*; this is the one that lets the user stop consenting without the
//! site's cooperation. A withdrawal path that needs the third party to
//! cooperate is not a withdrawal path.
//!
//! The command is a thin REST client, in the same shape as
//! [`crate::team_cmd`], because the decisions all belong server-side:
//! `platform/crates/ah-platform-api/src/third_party/revocation/admin.rs` owns
//! what a grant binds, which six things the user consented to, and what a
//! revocation does. Duplicating any of that here would create a second answer
//! to "what did I agree to?" that could drift from the enforced one.
//!
//! # The one decision this side *does* make
//!
//! [`render_grant`] **refuses** to display a grant whose payload is missing one
//! of the six bound things, rather than showing the user a short list.
//!
//! That is not defensive ornament. The user is being asked to decide whether to
//! revoke, and an account surface that silently showed four of the six things
//! they agreed to would produce a *confidently wrong* decision — the user would
//! conclude the grant does not cover what it in fact covers. A visible refusal
//! is recoverable; a short list is not, because nothing about it looks wrong.
//! The same invariant is enforced independently in the WebUI
//! (`webui/app/src/components/platform/GrantManager.tsx`), because the two
//! surfaces are reached by different users on different days.

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};

use crate::rest_cli::{RestTargetArgs, print_json, write_stdout_line};

/// The six things a grant binds (spec line 261), by the stable ids the platform
/// emits.
///
/// Mirrors `ConsentedBinding::ALL` in
/// `platform/crates/ah-platform-api/src/third_party/revocation/admin.rs`. It is
/// a *client-side expectation*, not a second source of truth: the titles,
/// explanations and values all come from the server, and this list exists only
/// so the client can tell that something is **missing**. A server that grew a
/// seventh bound thing would still render fine here; a server that stopped
/// sending one of these six would be refused, which is the direction that
/// matters.
pub const CONSENTED_BINDINGS: [&str; 6] = [
    "site_identity",
    "consented_origin_set",
    "data_and_tool_scope",
    "subscription_selection",
    "execution_policy",
    "limits",
];

/// One of the six bound things, as the platform renders it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundThingRow {
    /// The stable id, one of [`CONSENTED_BINDINGS`].
    pub binding: String,
    /// The user-facing heading.
    pub title: String,
    /// The one-line explanation shown under the heading.
    pub explanation: String,
    /// The canonical values, keyed by canonical `authorization_request_v1`
    /// field name, exactly as they were signed at consent.
    #[serde(default)]
    pub values: serde_json::Map<String, serde_json::Value>,
}

/// One grant, as the account surface shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThirdPartyGrant {
    /// The grant id, which is what `ah grants revoke` takes.
    pub grant_id: String,
    /// The third-party client.
    pub client_id: String,
    /// The current epoch.
    pub epoch: u64,
    /// `active` | `suspended` | `revoked`.
    pub status: String,
    /// Whether the grant is waiting for the user to consent again.
    #[serde(default)]
    pub requires_reconsent: bool,
    /// The six bound things.
    #[serde(default)]
    pub bound: Vec<BoundThingRow>,
}

/// The listing response.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct GrantListResponse {
    /// The grants.
    #[serde(default)]
    pub grants: Vec<ThirdPartyGrant>,
}

/// The `POST /tp/grant/revoke` body, matching the M1 contract's
/// `GrantRevokeRequest`.
#[derive(Debug, Clone, Serialize)]
struct GrantRevokeRequest<'a> {
    grant_id: &'a str,
    epoch: u64,
    reason: &'a str,
}

/// The `GrantRevokeResponse`.
#[derive(Debug, Clone, Deserialize)]
pub struct GrantRevokeResponse {
    /// The grant.
    pub grant_id: String,
    /// The epoch the revocation published.
    pub new_epoch: u64,
    /// Relay sockets closed synchronously by it.
    #[serde(default)]
    pub sockets_closed: u64,
    /// Server clock at revocation.
    #[serde(default)]
    pub revoked_at: i64,
}

/// Why a grant could not be displayed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrantRenderDefect {
    /// The payload does not carry all six bound things.
    MissingBoundThings {
        /// The grant.
        grant_id: String,
        /// The ids that were absent, in the spec's order.
        missing: Vec<&'static str>,
    },
}

impl std::fmt::Display for GrantRenderDefect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingBoundThings { grant_id, missing } => write!(
                f,
                "grant `{grant_id}` was returned without {} of the six things a grant binds \
                 ({}), so it is not shown: deciding whether to revoke a grant from a partial \
                 list of what it covers is worse than not seeing it at all",
                missing.len(),
                missing.join(", ")
            ),
        }
    }
}

impl std::error::Error for GrantRenderDefect {}

/// Which of the six bound things a payload is missing, in the spec's order.
///
/// A separately callable predicate rather than an `if` inside [`render_grant`],
/// so a test can feed it a payload it must reject and observe exactly which
/// rows it reports — which a "the render failed" assertion cannot show.
pub fn missing_bound_things(grant: &ThirdPartyGrant) -> Vec<&'static str> {
    CONSENTED_BINDINGS
        .iter()
        .copied()
        .filter(|expected| !grant.bound.iter().any(|row| row.binding == *expected))
        .collect()
}

/// Render one grant for a terminal, or refuse it.
pub fn render_grant(grant: &ThirdPartyGrant) -> Result<Vec<String>, GrantRenderDefect> {
    let missing = missing_bound_things(grant);
    if !missing.is_empty() {
        return Err(GrantRenderDefect::MissingBoundThings {
            grant_id: grant.grant_id.clone(),
            missing,
        });
    }
    let mut lines = vec![
        format!("{} ({})", grant.client_id, grant.grant_id),
        format!("  status: {}", grant.status),
        format!("  epoch:  {}", grant.epoch),
    ];
    if grant.requires_reconsent {
        lines.push(
            "  This grant is suspended: one of the terms below changed, and it will not work \
             again until you consent to the new terms."
                .to_string(),
        );
    }
    // Rendered in the order the platform sent, which is the spec's order.
    for row in &grant.bound {
        lines.push(format!("  {}", row.title));
        lines.push(format!("    {}", row.explanation));
        for (name, value) in &row.values {
            lines.push(format!("    {name}: {}", render_value(value)));
        }
    }
    Ok(lines)
}

/// Render a canonical JSON value compactly.
fn render_value(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Null => "(none)".to_string(),
        serde_json::Value::Array(items) if items.iter().all(serde_json::Value::is_string) => items
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect::<Vec<_>>()
            .join(", "),
        other => other.to_string(),
    }
}

/// `ah grants` command group.
#[derive(Debug, Clone, Args)]
pub struct GrantsArgs {
    #[command(subcommand)]
    pub command: GrantsCommands,
}

/// The subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum GrantsCommands {
    /// List the third-party grants on your account, with the six things each
    /// one binds.
    List(GrantsListArgs),
    /// Revoke a grant. Closes its relay sockets, terminates its in-flight tool
    /// calls, and prevents it reconnecting; the site must ask for consent again.
    Revoke(GrantsRevokeArgs),
}

/// `ah grants list`.
#[derive(Debug, Clone, Args)]
pub struct GrantsListArgs {
    #[command(flatten)]
    pub target: RestTargetArgs,

    /// Emit the platform's JSON instead of human output.
    #[arg(long)]
    pub json: bool,
}

/// `ah grants revoke`.
#[derive(Debug, Clone, Args)]
pub struct GrantsRevokeArgs {
    #[command(flatten)]
    pub target: RestTargetArgs,

    /// The grant id, as shown by `ah grants list`.
    pub grant_id: String,

    /// Emit the platform's JSON instead of human output.
    #[arg(long)]
    pub json: bool,
}

impl GrantsArgs {
    /// Run the command.
    pub async fn run(self, config: &crate::config::Config) -> Result<()> {
        match self.command {
            GrantsCommands::List(args) => {
                let target = args.target.client(config)?;
                let response: GrantListResponse = target
                    .get_json("/api/v1/tp/grants")
                    .await
                    .context("failed to list third-party grants")?;
                if args.json {
                    return print_json(&response.grants);
                }
                if response.grants.is_empty() {
                    return write_stdout_line("No third-party grants on this account.");
                }
                // A grant the client cannot display in full is reported, not
                // skipped: an account surface that silently omits a grant is one
                // the user concludes they do not have.
                let mut defects = Vec::new();
                for grant in &response.grants {
                    match render_grant(grant) {
                        Ok(lines) => {
                            for line in lines {
                                write_stdout_line(&line)?;
                            }
                            write_stdout_line("")?;
                        }
                        Err(defect) => defects.push(defect),
                    }
                }
                if !defects.is_empty() {
                    for defect in &defects {
                        write_stdout_line(format!("WARNING: {defect}"))?;
                    }
                    bail!(
                        "{} of {} grants could not be displayed in full; \
                         revoke them from the platform UI or contact support",
                        defects.len(),
                        response.grants.len()
                    );
                }
                Ok(())
            }
            GrantsCommands::Revoke(args) => {
                let target = args.target.client(config)?;
                // The epoch the revocation is against is read from the server's
                // own listing rather than taken as a flag: the M1 contract keys
                // the revoke endpoint's replay cache on `grant+epoch`, and a
                // user-supplied epoch would let a stale retry be replayed.
                let listing: GrantListResponse = target
                    .get_json("/api/v1/tp/grants")
                    .await
                    .context("failed to read the grant before revoking it")?;
                let Some(grant) =
                    listing.grants.iter().find(|grant| grant.grant_id == args.grant_id)
                else {
                    bail!("no grant `{}` on this account", args.grant_id);
                };
                let response: GrantRevokeResponse = target
                    .post_json(
                        "/api/v1/tp/grant/revoke",
                        &GrantRevokeRequest {
                            grant_id: &grant.grant_id,
                            epoch: grant.epoch,
                            reason: "user_revoked",
                        },
                    )
                    .await
                    .context("failed to revoke the grant")?;
                if args.json {
                    return print_json(&serde_json::json!({
                        "grant_id": response.grant_id,
                        "new_epoch": response.new_epoch,
                        "sockets_closed": response.sockets_closed,
                        "revoked_at": response.revoked_at,
                    }));
                }
                write_stdout_line(format!(
                    "Revoked {} (grant {}). Epoch is now {}; {} relay socket(s) closed.",
                    grant.client_id, response.grant_id, response.new_epoch, response.sockets_closed
                ))?;
                write_stdout_line(
                    "The site must ask for your consent again before it can use your account.",
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(binding: &str) -> BoundThingRow {
        BoundThingRow {
            binding: binding.to_string(),
            title: format!("Title of {binding}"),
            explanation: format!("What {binding} means"),
            values: serde_json::Map::from_iter([(
                format!("{binding}_field"),
                json!(format!("{binding}_value")),
            )]),
        }
    }

    fn complete_grant() -> ThirdPartyGrant {
        ThirdPartyGrant {
            grant_id: "grant-1".to_string(),
            client_id: "acme-docs".to_string(),
            epoch: 3,
            status: "active".to_string(),
            requires_reconsent: false,
            bound: CONSENTED_BINDINGS.iter().map(|b| row(b)).collect(),
        }
    }

    /// The positive control. Without it every refusal below would be satisfied
    /// by a renderer that refuses everything.
    #[test]
    #[serial_test::parallel(env)]
    fn a_complete_grant_renders_every_bound_thing() {
        let grant = complete_grant();
        assert_eq!(missing_bound_things(&grant), Vec::<&str>::new());
        let lines = render_grant(&grant).expect("a complete grant renders").join("\n");
        for binding in CONSENTED_BINDINGS {
            assert!(
                lines.contains(&format!("Title of {binding}")),
                "the rendering omits `{binding}`"
            );
            assert!(
                lines.contains(&format!("What {binding} means")),
                "the rendering omits the explanation of `{binding}`"
            );
            assert!(
                lines.contains(&format!("{binding}_value")),
                "the rendering omits the value under `{binding}`"
            );
        }
        assert!(lines.contains("acme-docs (grant-1)"));
        assert!(lines.contains("epoch:  3"));
    }

    /// A grant missing ANY ONE of the six is refused — each of the six
    /// separately, so the check cannot be satisfied by noticing only one.
    #[test]
    #[serial_test::parallel(env)]
    fn a_grant_missing_any_one_bound_thing_is_refused() {
        for dropped in CONSENTED_BINDINGS {
            let mut grant = complete_grant();
            grant.bound.retain(|row| row.binding != dropped);
            assert_eq!(
                missing_bound_things(&grant),
                vec![dropped],
                "dropping `{dropped}` must be reported as exactly that"
            );
            assert_eq!(
                render_grant(&grant),
                Err(GrantRenderDefect::MissingBoundThings {
                    grant_id: "grant-1".to_string(),
                    missing: vec![dropped],
                }),
                "a grant without `{dropped}` must not be displayed"
            );
            // And the message names it, so the user is told what is wrong
            // rather than being shown a blank.
            let message = format!("{}", render_grant(&grant).expect_err("refused"));
            assert!(
                message.contains(dropped),
                "the refusal must name `{dropped}`"
            );
        }
    }

    /// Several missing at once are all reported, in the spec's order.
    #[test]
    #[serial_test::parallel(env)]
    fn every_missing_bound_thing_is_reported_in_order() {
        let mut grant = complete_grant();
        grant.bound.retain(|row| row.binding == "data_and_tool_scope");
        assert_eq!(
            missing_bound_things(&grant),
            vec![
                "site_identity",
                "consented_origin_set",
                "subscription_selection",
                "execution_policy",
                "limits",
            ]
        );
        // An empty payload reports all six rather than rendering an empty page.
        grant.bound.clear();
        assert_eq!(missing_bound_things(&grant).len(), 6);
    }

    /// An EXTRA bound thing the server grew later is tolerated: the client's
    /// list is an expectation of what must be present, not a whitelist of what
    /// may be.
    #[test]
    #[serial_test::parallel(env)]
    fn a_seventh_bound_thing_is_rendered_rather_than_refused() {
        let mut grant = complete_grant();
        grant.bound.push(row("something_new"));
        assert_eq!(missing_bound_things(&grant), Vec::<&str>::new());
        let lines = render_grant(&grant).expect("a superset still renders").join("\n");
        assert!(lines.contains("Title of something_new"));
    }

    /// The suspended banner appears only when the grant needs re-consent.
    #[test]
    #[serial_test::parallel(env)]
    fn the_reconsent_banner_tracks_the_flag() {
        let mut grant = complete_grant();
        assert!(!render_grant(&grant).expect("renders").join("\n").contains("suspended"));
        grant.requires_reconsent = true;
        grant.status = "suspended".to_string();
        assert!(
            render_grant(&grant)
                .expect("renders")
                .join("\n")
                .contains("consent to the new terms")
        );
    }

    /// The payload decodes from exactly the JSON the platform emits.
    ///
    /// Pinned as a literal rather than round-tripped through this module's own
    /// `Serialize`, which would pass even if both sides were wrong together.
    #[test]
    #[serial_test::parallel(env)]
    fn the_platform_payload_decodes() {
        let payload = r#"{
          "grant_id": "grant-1",
          "user_id": "user-1",
          "client_id": "acme-docs",
          "epoch": 2,
          "status": "suspended",
          "requires_reconsent": true,
          "bound": [
            {
              "binding": "site_identity",
              "title": "Site identity",
              "explanation": "Which third-party site this grant is for.",
              "values": { "client_id": "acme-docs" }
            }
          ]
        }"#;
        let grant: ThirdPartyGrant = serde_json::from_str(payload).expect("decodes");
        assert_eq!(grant.grant_id, "grant-1");
        assert_eq!(grant.epoch, 2);
        assert!(grant.requires_reconsent);
        assert_eq!(grant.bound.len(), 1);
        assert_eq!(grant.bound[0].title, "Site identity");
        // ...and this one-row payload is exactly the case that must be refused.
        assert_eq!(missing_bound_things(&grant).len(), 5);
        assert!(render_grant(&grant).is_err());
    }

    /// Values render readably rather than as raw JSON where it matters.
    #[test]
    #[serial_test::parallel(env)]
    fn values_render_readably() {
        assert_eq!(
            render_value(&json!("https://app.example.com")),
            "https://app.example.com"
        );
        assert_eq!(render_value(&json!(null)), "(none)");
        assert_eq!(render_value(&json!(["a", "b"])), "a, b");
        assert_eq!(render_value(&json!(42)), "42");
        // A non-string array is not silently flattened into something that
        // looks like a list of origins.
        assert_eq!(render_value(&json!([1, 2])), "[1,2]");
    }
}
