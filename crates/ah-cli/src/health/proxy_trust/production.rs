// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! This device's proxy trust context, and the CLI entry points: the section
//! of `ah health` and `ah health fix-proxy-trust`.

use std::io::{BufRead as _, IsTerminal as _, Write as _};
use std::path::PathBuf;
use std::sync::Arc;

use ah_config_types::llm_proxy::{LlmProxyMode, select_llm_proxy_mode};
use ah_proxy_ca_custody::{CustodyPlatform, KeystoreInteraction};
use clap::Args;

use super::repair::{Action, Conversation, Mode, RepairReport, repair};
use super::{CaCheck, ProxyTrustContext, RemoteCaSource, checks, inspect, system_trust};
use crate::llm_proxy_client::RemoteProxyClient;

/// `ah health fix-proxy-trust`.
#[derive(Args, Debug, Clone, Default)]
pub struct FixProxyTrustArgs {
    /// Also repair the CA of the `llm-api-proxy serve-remote --state-dir` DIR
    /// on this host
    #[arg(long = "proxy-state-dir", value_name = "DIR")]
    pub proxy_state_dir: Option<PathBuf>,

    /// Explain the changes that would be made and make none
    #[arg(long = "dry-run")]
    pub dry_run: bool,

    /// Emit the checks and the changes as JSON
    #[arg(long)]
    pub json: bool,

    /// Answer yes to every question except deleting a key file, and make the
    /// changes without a terminal. For the installer's privileged step
    /// (`specs/Remote-LLM-Proxy-Trust.md` § CA trust and key custody, "At
    /// installation"); the trust changes still need macOS's own
    /// authorization dialog on the Mac's screen.
    #[arg(long, conflicts_with = "dry_run")]
    pub yes: bool,
}

/// The remote proxy CA of the configured `[llm-proxy]` server.
struct ConfiguredRemote {
    client: RemoteProxyClient,
    url: String,
}

#[async_trait::async_trait]
impl RemoteCaSource for ConfiguredRemote {
    fn proxy_url(&self) -> String {
        self.url.clone()
    }

    fn cached(&self) -> Option<String> {
        std::fs::read_to_string(self.client.ca_cache_path()).ok()
    }

    async fn verified(&self) -> Result<String, String> {
        self.client
            .verified_ca()
            .await
            .map(|ca| ca.pem)
            .map_err(|error| error.to_string())
    }

    async fn ca_report(&self) -> super::ServerCaReport {
        use super::ServerCaReport;
        use crate::llm_proxy_client::{CA_REPORT_TIMEOUT, CaReportError};
        match self.client.ca_report(CA_REPORT_TIMEOUT).await {
            Ok(report) => ServerCaReport::Current(report.sha256),
            Err(CaReportError::Unavailable(reason)) => ServerCaReport::Unavailable(reason),
            Err(CaReportError::PinRefused { pinned, reported }) => {
                ServerCaReport::PinRefused { pinned, reported }
            }
        }
    }
}

/// The configured remote proxy, when `[llm-proxy]` selects remote mode.
pub(super) fn configured_remote() -> Option<Arc<dyn RemoteCaSource>> {
    let config = crate::config::load_config(None, None, None).ok()?;
    let mode = select_llm_proxy_mode(config.config.llm_proxy(), None).ok()?;
    let LlmProxyMode::Remote(proxy) = mode else {
        return None;
    };
    let url = proxy.url.origin().to_string();
    match RemoteProxyClient::for_config(proxy, &config) {
        Ok(client) => Some(Arc::new(ConfiguredRemote { client, url })),
        Err(error) => {
            tracing::warn!(error = %error, "the configured LLM proxy cannot be checked");
            None
        }
    }
}

/// This device's context: the OS store (with `ah` and `llm-api-proxy` as
/// the key's users), the system trust settings, the LLM proxy state
/// directory, the configured remote proxy and `serve_remote_dir`.
pub fn production_context(
    interaction: KeystoreInteraction,
    serve_remote_dir: Option<PathBuf>,
) -> anyhow::Result<ProxyTrustContext> {
    // The CLI tests' fakes; a release build has no such seam.
    #[cfg(debug_assertions)]
    if let Some(ctx) = super::test_seam::context_from_env(serve_remote_dir.clone())? {
        return Ok(ctx);
    }
    let proxy_bin: Vec<PathBuf> = crate::agent_launchers::find_llm_api_proxy_bin()
        .into_iter()
        .map(PathBuf::from)
        .collect();
    Ok(ProxyTrustContext {
        platform: CustodyPlatform::current(),
        key_store: llm_api_proxy::device_ca::os_key_store(interaction, "llm-api-proxy", &proxy_bin),
        system_trust: system_trust::production(),
        state_dir: crate::llm_proxy_client::default_state_dir()?,
        remote: configured_remote(),
        serve_remote_dir,
        // Set only when this command runs inside a unit that loads
        // credentials (decision Q62).
        systemd_credential: ah_proxy_ca_custody::SystemdCredential::from_env(),
    })
}

/// The **Proxy trust** checks for `ah health` (no dialog, no network).
pub fn collect_for_health(serve_remote_dir: Option<PathBuf>) -> anyhow::Result<Vec<CaCheck>> {
    let ctx = production_context(KeystoreInteraction::NotAllowed, serve_remote_dir)?;
    let states = inspect(&ctx);
    Ok(checks(&ctx, &states))
}

/// The terminal conversation: explanations on stdout (stderr with
/// `--json`), answers from stdin.
struct TerminalConversation {
    to_stderr: bool,
    assume_yes: bool,
}

impl TerminalConversation {
    #[allow(clippy::disallowed_methods)] // the repair command talks to the operator by design
    fn line(&self, text: &str) {
        if self.to_stderr {
            eprintln!("{text}");
        } else {
            println!("{text}");
        }
    }
}

impl Conversation for TerminalConversation {
    fn say(&mut self, text: &str) {
        self.line(text);
    }

    fn confirm(&mut self, action: Action, question: &str) -> bool {
        if self.assume_yes {
            // The installer's consent covers every change but deleting a key
            // file, which RLP-AREQ4 leaves to the operator.
            let yes = action != Action::DeleteKeyFile;
            self.line(&format!(
                "{question}{}",
                if yes {
                    "yes (--yes)"
                } else {
                    "no (--yes never deletes a key file)"
                }
            ));
            return yes;
        }
        let mut out: Box<dyn std::io::Write> = if self.to_stderr {
            Box::new(std::io::stderr())
        } else {
            Box::new(std::io::stdout())
        };
        let _ = write!(out, "{question}");
        let _ = out.flush();
        let mut answer = String::new();
        if std::io::stdin().lock().read_line(&mut answer).is_err() {
            return false;
        }
        matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
    }
}

/// Run `ah health fix-proxy-trust`; returns the exit code.
pub async fn run_fix_proxy_trust(args: FixProxyTrustArgs) -> anyhow::Result<i32> {
    let terminal = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let mode = if args.dry_run || (!terminal && !args.yes) {
        Mode::Explain
    } else {
        Mode::Apply
    };
    let interaction = if mode == Mode::Apply {
        // A dialog may be answered: the operator is at the terminal, or the
        // installer runs in their graphical session.
        KeystoreInteraction::Allowed
    } else {
        KeystoreInteraction::NotAllowed
    };
    let ctx = production_context(interaction, args.proxy_state_dir.clone())?;
    let mut conversation = TerminalConversation {
        to_stderr: args.json,
        assume_yes: args.yes,
    };
    let report = repair(&ctx, &mut conversation, mode).await;
    emit(&report, args.json, &mut conversation)?;
    Ok(report.exit_code())
}

fn emit(
    report: &RepairReport,
    json: bool,
    conversation: &mut TerminalConversation,
) -> anyhow::Result<()> {
    if json {
        #[allow(clippy::disallowed_methods)] // JSON output on stdout by design
        {
            println!("{}", serde_json::to_string_pretty(report)?);
        }
    } else {
        conversation.say(super::format_human(&report.checks).trim_end());
        // A trust change that failed for a known cause (decision Q102) is
        // repeated last, where an operator reading the end of the output, or
        // a rollout's log tail, sees it.
        for explanation in report.failure_explanations() {
            conversation.say(&format!("\nProxy trust not established: {explanation}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `--yes` (the installer's step) accepts every change but deleting a
    /// key file, which stays the operator's own confirmation (RLP-AREQ4,
    /// `specs/CLI/repo.md` § ah health fix-proxy-trust). It answers without
    /// reading stdin.
    #[test]
    #[serial_test::parallel(env)]
    fn yes_accepts_every_change_but_deleting_a_key_file() {
        let mut conversation = TerminalConversation {
            to_stderr: true,
            assume_yes: true,
        };
        for action in [
            Action::CreateDeviceCa,
            Action::MoveKeyToOsStore,
            Action::RestrictKeyAccess,
            Action::TrustCa,
            Action::UntrustStaleCa,
        ] {
            assert!(conversation.confirm(action, "? "), "{action:?}");
        }
        assert!(!conversation.confirm(Action::DeleteKeyFile, "? "));
    }
}
