// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `native-stream` delivery tier (`specs/Agent-Notification-Channel.md`
//! § "Tiers", milestone M9): the agent runs `ah agent monitor` under its own
//! background stream-watching tool, and every event line reaches the
//! conversation as it is produced.
//!
//! Nothing outside the agent can start the monitor there — the harness only
//! routes a command's output back into the conversation when the *model*
//! called the tool. So the LLM API proxy does it on the session's first
//! request: it answers with a synthesized assistant turn that calls the tool
//! on `ah agent monitor` (§ "Proxy first-response monitor bootstrap"). This
//! module resolves what that turn needs from the capability record — which
//! tool, which fields, for which versions — and the exact command, into the
//! [`MonitorBootstrapSpec`] the launcher hands the proxy.
//!
//! ## The command
//!
//! [`monitor_command`] is bound to its session at launch, for the reason the
//! notification hook is ([`super::hook`], "Binding the hook to its session"):
//! `ah agent start` scrubs `AH_HOME` and `AH_DAEMON_DB_PATH` from the agent,
//! so the session and the absolute daemon database travel on the command
//! line as `--session=<id> --database=<path>`.
//!
//! It also sets `AH_SESSION_ID` to that session for the monitor process. A
//! monitor whose target session is the session it runs inside is that
//! session's **own** reader, and records its presence so a proxy does not
//! start a second one (`ah_notification_routing::MonitorPresence`); a
//! supervisor watching a child's queue from elsewhere is not, and records
//! nothing. The bootstrapped monitor is the agent's own reader by
//! construction, but `AH_SESSION_ID` does not reach the agent on every launch
//! path, so the command states it rather than relying on the environment.
//! Every word is shell-quoted: the harness runs the command through a POSIX
//! shell (Claude Code's `Monitor` uses its Bash runner, Git Bash on Windows).

use std::path::{Path, PathBuf};

use ah_domain_types::monitor_bootstrap::MonitorBootstrapSpec;

use super::capability::{NotificationCapability, StreamTier};
use super::hook::HookBinding;

/// The shell command that streams `binding`'s session queue with `ah_binary`
/// (module docs, "The command").
pub fn monitor_command(ah_binary: &Path, binding: &HookBinding) -> String {
    let session = binding.session_id();
    // `HookBinding::new` guarantees the database path is UTF-8.
    let database = binding.database().to_string_lossy();
    [
        format!("AH_SESSION_ID={}", shell_words::quote(session)),
        shell_words::quote(&ah_binary.to_string_lossy()).into_owned(),
        "agent".to_string(),
        "monitor".to_string(),
        shell_words::quote(&format!("--session={session}")).into_owned(),
        shell_words::quote(&format!("--database={database}")).into_owned(),
    ]
    .join(" ")
}

/// The monitor bootstrap for a session of the agent `capability` describes,
/// or `None` when the agent has no background stream-watching tool verified
/// for its reported version — in which case the session is not bootstrapped
/// and the proxy forwards its first request untouched.
///
/// `ledger` is where the proxy records the synthesized turn; `None` lets the
/// transparent-capture proxy default it into its capture directory.
pub fn monitor_bootstrap_spec(
    capability: &NotificationCapability,
    ah_binary: &Path,
    binding: &HookBinding,
    ledger: Option<PathBuf>,
) -> Option<MonitorBootstrapSpec> {
    let StreamTier::Verified {
        tool,
        user_agent_product,
        verified_first,
        verified_last,
        ..
    } = &capability.stream
    else {
        return None;
    };
    // A verified tier implies a reported version (an unreported one does not
    // qualify), but the spec carries it, so it is required here too.
    let agent_version = capability.reported_version.clone()?;
    Some(MonitorBootstrapSpec {
        agent: capability.agent.clone(),
        agent_version,
        verified_first: verified_first.clone(),
        verified_last: verified_last.clone(),
        user_agent_product: user_agent_product.clone(),
        tool: tool.clone(),
        session_id: binding.session_id().to_string(),
        database: Some(binding.database().to_path_buf()),
        command: monitor_command(ah_binary, binding),
        ledger,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notification_capability::notification_capability;
    use ah_core::AgentType;

    fn binding() -> HookBinding {
        HookBinding::new("ses-a b", "/var/lib/ah home/daemon.sqlite").expect("bindable")
    }

    #[test]
    fn the_command_names_the_session_and_database_and_runs_as_the_sessions_own_reader() {
        let command = monitor_command(Path::new("/opt/ah/bin/ah"), &binding());
        assert_eq!(
            command,
            "AH_SESSION_ID='ses-a b' /opt/ah/bin/ah agent monitor '--session=ses-a b' \
             '--database=/var/lib/ah home/daemon.sqlite'"
        );
        let words = shell_words::split(&command).expect("the command is valid shell");
        assert_eq!(words[0], "AH_SESSION_ID=ses-a b");
        assert_eq!(words[5], "--database=/var/lib/ah home/daemon.sqlite");
    }

    #[test]
    fn only_a_verified_stream_tool_yields_a_bootstrap() {
        let ah = Path::new("/opt/ah/bin/ah");
        let verified = notification_capability(&AgentType::ClaudeCode, Some("2.1.272"));
        let spec = monitor_bootstrap_spec(&verified, ah, &binding(), None).expect("verified");
        assert_eq!(spec.validate(), Ok(()));
        assert_eq!(spec.tool.name, "Monitor");
        assert_eq!(spec.session_id, "ses-a b");
        assert_eq!(spec.user_agent_product, "claude-cli");
        assert_eq!(spec.command, monitor_command(ah, &binding()));

        let out_of_range = notification_capability(&AgentType::ClaudeCode, Some("2.1.139"));
        assert_eq!(
            monitor_bootstrap_spec(&out_of_range, ah, &binding(), None),
            None
        );
        let no_tool = notification_capability(&AgentType::Codex, Some("0.162.1"));
        assert_eq!(monitor_bootstrap_spec(&no_tool, ah, &binding(), None), None);
    }
}
