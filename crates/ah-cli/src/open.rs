// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah open`: an `agent-harbor://` link from the operating system, and the
//! editor URI helpers (`ah open vim`).
//!
//! `ah open <url>` is what the OS URL handler (`ah-url-handler`) runs for a
//! link (`specs/Handling-AH-URL-Scheme.md`; `specs/Intents.md` § Origins, D1).
//! Its origin is `os`, whoever runs it: an agent, a script or a hook can run
//! it as easily as the user. It decides with the one resolver
//! ([`ah_intents::decide`]), reading `intents.from-links.session-popup` from
//! the configuration it loads at start, so a change takes effect on the next
//! link, and hands the decided intent to the surface that shows its target:
//!
//! - a session popup goes to the session's live viewers through the daemon
//!   (`ah session popup`'s path), as [`ViewerIntent::AskFirst`] when the key
//!   says `ask`, so the viewer confirms before it opens it;
//! - an account switch goes to the viewers as Switch Account with its own
//!   confirmation;
//! - a page link whose surface is the TUI goes to the primary dashboard
//!   (`ah tui open`'s path), and a `shared/` link to the joiner, which asks
//!   for a `drive` grant itself;
//! - a link no viewer or dashboard takes, and a link for the app, goes to the
//!   app, else a running WebUI in the browser, else nowhere, with a message
//!   naming `ah tui` and `ah webui`; a popup that asks is confirmed on `ah
//!   open`'s own terminal when nothing else can ask, and refused without one
//!   ([`crate::open_fallback`], AUL-AREQ4 and AUL-AREQ5);
//! - a refused link opens nothing.
//!
//! It prints one JSON line saying what happened, as `ah tui open --json` and
//! `ah session popup` do, for the URL handler to read.

use ah_process_output::ReliableOutput;
use std::process::Command;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};

use crate::config::Config;

#[derive(Debug, Clone, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct OpenArgs {
    #[command(subcommand)]
    pub command: Option<OpenCommand>,
    /// An `agent-harbor://` link, as the OS URL handler receives it.
    #[arg(value_name = "URL")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Subcommand)]
pub enum OpenCommand {
    /// Open an Agent Harbor URI in the most-recently-focused Neovim instance.
    Vim(OpenVimArgs),
}

#[derive(Debug, Clone, Args)]
pub struct OpenVimArgs {
    /// Agent Harbor URI to open.
    pub uri: String,
    /// Override the Neovim RPC listen address. Defaults to $NVIM_LISTEN_ADDRESS.
    #[arg(long)]
    pub server: Option<String>,
}

impl OpenArgs {
    /// `resolved` is the resolved configuration (after the policy floor) the
    /// link's decision reads.
    pub async fn run(self, config: &Config, resolved: &serde_json::Value) -> Result<()> {
        match (self.command, self.url) {
            (Some(OpenCommand::Vim(args)), _) => args.run(config).await,
            (None, Some(url)) => open_link(config, &url, link_policy(resolved)).await,
            (None, None) => bail!("name an agent-harbor:// link, or a subcommand"),
        }
    }
}

/// The link policy in the resolved configuration: `intents.from-links.
/// session-popup`, after the policy floor (a lower-trust layer can only make
/// it stricter). A value the floor let through that is not one of the two is
/// read as `ask`, the stricter.
pub fn link_policy(resolved: &serde_json::Value) -> ah_intents::LinkPolicy {
    use ah_config_types::intents::SessionPopupFromLinks;
    let value = resolved
        .get("intents")
        .and_then(|intents| intents.get("from-links"))
        .and_then(|links| links.get("session-popup"))
        .and_then(serde_json::Value::as_str);
    ah_intents::LinkPolicy {
        session_popup: match value {
            None | Some("open") => SessionPopupFromLinks::Open,
            Some(_) => SessionPopupFromLinks::Ask,
        },
    }
}

/// The JSON line `ah open` prints.
fn print_outcome(outcome: &serde_json::Value) -> Result<()> {
    crate::rest_cli::write_stdout_line(outcome.to_string())
}

/// The wire popup of an intent's popup.
fn viewer_popup(popup: ah_intents::SessionPopup) -> ah_core::dashboard_wire::ViewerPopup {
    use ah_core::dashboard_wire::ViewerPopup;
    use ah_intents::SessionPopup;
    match popup {
        SessionPopup::Cost => ViewerPopup::Cost,
        SessionPopup::Context => ViewerPopup::Context,
        SessionPopup::Account => ViewerPopup::Account,
        SessionPopup::Version => ViewerPopup::Version,
    }
}

/// A popup's name in a confirmation's words.
fn popup_words(popup: ah_core::dashboard_wire::ViewerPopup) -> &'static str {
    use ah_core::dashboard_wire::ViewerPopup;
    match popup {
        ViewerPopup::Cost => "cost",
        ViewerPopup::Context => "context",
        ViewerPopup::Account => "account",
        ViewerPopup::Version => "version",
    }
}

/// A link no viewer or dashboard took (AUL-AREQ4): the app when it is
/// installed (it decides and asks itself); else, after the terminal
/// confirmation `ask` names when one is needed (AUL-AREQ5), the route in the
/// browser on a running WebUI; else nowhere. Starts nothing.
async fn fall_back(
    url: &str,
    intent: &ah_intents::Intent,
    ask: Option<&str>,
    control_sock: &std::path::Path,
) -> Result<()> {
    use crate::open_fallback::{self as fallback, LinkChoice};
    use serde_json::json;

    if let Some(app) = fallback::find_app() {
        fallback::hand_to_app(&app, url).context("starting the Agent Harbor app")?;
        return print_outcome(&json!({"outcome": "app"}));
    }
    if let Some(action) = ask {
        match fallback::ask_on_terminal(action)? {
            None => {
                print_outcome(&json!({"outcome": "refused", "reason": "needs-confirmation"}))?;
                bail!("the link needs a confirmation, and there is no terminal to ask on");
            }
            Some(LinkChoice::Open) => {}
            Some(choice) => {
                let word = if choice == LinkChoice::TimedOut {
                    "timed-out"
                } else {
                    "cancelled"
                };
                return print_outcome(&json!({"outcome": word}));
            }
        }
    }
    let Some(route) = fallback::route_for(intent) else {
        return print_outcome(&json!({"outcome": "nowhere"}));
    };
    match fallback::running_webui_base(control_sock).await {
        Some(base) => {
            let page = format!("{}{route}", base.trim_end_matches('/'));
            fallback::open_in_browser(&page).context("opening the browser")?;
            print_outcome(&json!({"outcome": "browser"}))
        }
        None => {
            print_outcome(&json!({"outcome": "nowhere"}))?;
            bail!(
                "no viewer, app or WebUI is running to open the link; start one with                  `ah tui` or `ah webui`"
            )
        }
    }
}

/// Decide `url` from origin `os` under `policy` and hand it to its surface.
async fn open_link(config: &Config, url: &str, policy: ah_intents::LinkPolicy) -> Result<()> {
    use ah_core::dashboard_wire::{DeliverOutcome, OpenTarget, ViewerIntent};
    use ah_intents::{
        AuditEntry, Confirmation, Decision, Grant, Intent, LinkSurface, OpenPage, Origin,
    };
    use serde_json::json;

    let origin = Origin::Os;
    let intent = match ah_intents::parse_intent(url) {
        Ok(intent) => intent,
        Err(refusal) => {
            // The link is not logged as it stands: only the refusal's code.
            tracing::info!(
                origin = "os",
                reason = refusal.code(),
                "intent refused: malformed link"
            );
            print_outcome(&json!({"outcome": "refused", "reason": refusal.code()}))?;
            bail!(
                "the link is not one Agent Harbor opens ({})",
                refusal.code()
            );
        }
    };
    let decision = ah_intents::decide(&intent, &origin, Grant::NotHeld, &policy);
    tracing::info!(
        "{}",
        AuditEntry {
            intent: &intent,
            origin: &origin,
            decision,
        }
    );
    let control_sock = ah_server::paths::control_socket_path_from_env_or_default();
    let deliver = |session: &str, viewer: ViewerIntent| {
        let session = session.to_string();
        let control_sock = control_sock.clone();
        async move {
            crate::dashboard_lease::deliver_to_viewers(&control_sock, &session, viewer)
                .await
                .map_err(anyhow::Error::msg)
        }
    };
    match (&intent, decision) {
        (_, Decision::Refuse(reason)) => {
            print_outcome(&json!({"outcome": "refused", "reason": reason.as_str()}))?;
            bail!("the link was refused ({})", reason.as_str())
        }
        // A session popup: at once, or asked for in the viewer.
        (Intent::SessionPopup { session, popup }, Decision::Run | Decision::Ask(_)) => {
            let popup = viewer_popup(*popup);
            let viewer = if decision == Decision::Run {
                ViewerIntent::Popup { popup }
            } else {
                ViewerIntent::AskFirst { popup }
            };
            let asks = decision != Decision::Run;
            match deliver(session.as_str(), viewer).await? {
                DeliverOutcome::NoViewer => {
                    let action = format!(
                        "open the {} popup of session {}",
                        popup_words(popup),
                        session.as_str()
                    );
                    fall_back(url, &intent, asks.then_some(action.as_str()), &control_sock).await
                }
                delivered => print_outcome(&serde_json::to_value(&delivered)?),
            }
        }
        // An account switch always asks, with Switch Account's own
        // confirmation in the viewer, its account preselected.
        (Intent::AccountSwitch { session, to }, _) => {
            let viewer = ViewerIntent::SwitchAccount {
                to: to.as_ref().map(|to| to.as_str().to_string()),
            };
            // With no viewer, the page's account popup has its own Switch
            // Account confirmation: nothing is asked here.
            match deliver(session.as_str(), viewer).await? {
                DeliverOutcome::NoViewer => fall_back(url, &intent, None, &control_sock).await,
                delivered => print_outcome(&serde_json::to_value(&delivered)?),
            }
        }
        // A shared session: the joiner, which asks for a `drive` grant.
        (
            Intent::OpenPage {
                page: OpenPage::Shared { .. },
                ..
            },
            Decision::Run,
        ) => crate::session_cmd::join_from_open_url(config, url.to_string()).await,
        // A page for the TUI: the primary dashboard.
        (
            Intent::OpenPage {
                page,
                surface: Some(LinkSurface::Tui),
            },
            Decision::Run,
        ) => {
            let target = match page {
                OpenPage::Task { id, .. } => OpenTarget::Task {
                    task_id: id.as_str().to_string(),
                },
                OpenPage::Portal { page } => OpenTarget::Portal {
                    page: (*page).to_string(),
                },
                OpenPage::Shared { .. } => unreachable!("matched above"),
            };
            target.validate().map_err(anyhow::Error::msg)?;
            let outcome = crate::dashboard_lease::open_on_primary(&control_sock, target)
                .await
                .map_err(anyhow::Error::msg)?;
            print_outcome(&serde_json::to_value(&outcome)?)
        }
        // A page for the app.
        (Intent::OpenPage { .. }, Decision::Run) => {
            fall_back(url, &intent, None, &control_sock).await
        }
        // Preparing an input command and creating a task ask in a surface
        // `ah open` does not reach; it opens nothing for them.
        (Intent::InputCommandPrepare { .. } | Intent::Create { .. }, _)
        | (
            Intent::OpenPage { .. },
            Decision::Ask(
                Confirmation::Intent | Confirmation::SwitchAccount | Confirmation::CreateFlow,
            ),
        ) => {
            print_outcome(&json!({"outcome": "refused", "reason": "not-offered"}))?;
            bail!("`ah open` does not run this link")
        }
    }
}

/// Whether `uri` is an `agent-harbor://shared/<id>?…` share link — the only
/// agent-harbor action that carries a cross-machine session share (and therefore
/// a `host=` origin and/or a capability token). Every other action stays a
/// local-only editor open. Detection is by the parsed scheme + `shared` authority
/// so a query-string `shared` value elsewhere can never masquerade as the action.
fn is_ah_shared_link(uri: &str) -> bool {
    url::Url::parse(uri)
        .ok()
        .filter(|u| u.scheme() == "agent-harbor")
        .and_then(|u| u.host_str().map(|host| host == "shared"))
        .unwrap_or(false)
}

impl OpenVimArgs {
    async fn run(self, config: &Config) -> Result<()> {
        if !self.uri.starts_with("agent-harbor://") {
            bail!("ah open vim only accepts agent-harbor:// URLs");
        }

        // A `agent-harbor://shared/<id>?st=<token>[&host=<origin>]` link is a
        // cross-machine session share, not a local editor location: route it to
        // the terminal joiner (`ah session join`) BEFORE the generic host/token
        // bail below. This is the *only* agent-harbor action that gains
        // cross-machine (host/token) support; the origin comes from the link's
        // `host=` param, else the configured `remote-server`. Any other action
        // carrying a host/token still hits the local-only refusal.
        if is_ah_shared_link(&self.uri) {
            return crate::session_cmd::join_from_open_url(config, self.uri).await;
        }

        if self.uri.contains("?host=")
            || self.uri.contains("&host=")
            || self.uri.contains("?token=")
            || self.uri.contains("&token=")
        {
            bail!("cross-machine agent-harbor host/token URLs are not supported locally");
        }

        let server = self
            .server
            .or_else(|| std::env::var("NVIM_LISTEN_ADDRESS").ok())
            .filter(|value| !value.trim().is_empty())
            .context("NVIM_LISTEN_ADDRESS is not set; cannot attach to a running Neovim")?;
        let uri_json = serde_json::to_string(&self.uri)?;
        let expr = format!("luaeval(\"require('agent-harbor.uri').open(_A)\", {uri_json})");
        let output = Command::new("nvim")
            .args(["--server", &server, "--remote-expr", &expr])
            .reliable_output()
            .context("running nvim --server for ah open vim")?;
        if output.status.success() {
            return Ok(());
        }
        bail!(
            "nvim --server failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::is_ah_shared_link;

    #[test]
    #[serial_test::parallel(env)]
    fn shared_action_links_route_to_the_joiner() {
        // The share action — with a host, a bare token, or neither — is a
        // cross-machine session share and must be recognized for joiner routing.
        assert!(is_ah_shared_link(
            "agent-harbor://shared/01ABCSESSION?st=tok&host=https://ah.example.com"
        ));
        assert!(is_ah_shared_link(
            "agent-harbor://shared/01ABCSESSION?st=tok"
        ));
        assert!(is_ah_shared_link("agent-harbor://shared/01ABCSESSION"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn non_shared_agent_harbor_actions_stay_local() {
        // Every other action stays a local editor open (and keeps the generic
        // host/token refusal), even when it carries a token/host query param.
        assert!(!is_ah_shared_link(
            "agent-harbor://file/src/main.rs?token=abc"
        ));
        assert!(!is_ah_shared_link(
            "agent-harbor://open/foo?host=https://ah.example.com"
        ));
        // A `shared` value elsewhere in the URL is not the action authority.
        assert!(!is_ah_shared_link("agent-harbor://file/shared?st=tok"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn non_agent_harbor_uris_are_not_shared_links() {
        assert!(!is_ah_shared_link(
            "https://ah.example.com/s/01ABCSESSION?st=t"
        ));
        assert!(!is_ah_shared_link("not a url"));
    }
}
