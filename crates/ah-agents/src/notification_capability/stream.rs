// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `native-stream` delivery tier (`specs/Agent-Notification-Channel.md`
//! § "Tiers", milestone M9): the agent runs `ah agent notifications` under its own
//! background stream-watching tool, and every event line reaches the
//! conversation as it is produced.
//!
//! Nothing outside the agent can start the monitor there — the harness only
//! routes a command's output back into the conversation when the *model*
//! called the tool. So the LLM API proxy does it on the session's first
//! request: it answers with a synthesized assistant turn that calls the tool
//! on `ah agent notifications` (§ "Proxy first-response monitor bootstrap"). This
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
//!
//! ## What else the spec carries
//!
//! - The session's **organization**, from the binding: the session id means
//!   something only inside it, and the proxy that reads the session's monitor
//!   presence (the managed proxy serves every organization from one process)
//!   must not guess it from its own environment.
//! - How the harness **announces the tool when it defers it** behind tool
//!   search, and how its requests **name their conversation** — copied from the
//!   capability record — plus the conversation id the launcher pinned for the
//!   session's own top-level conversation, so the proxy bootstraps that
//!   conversation and never a sub-agent's or another process's.
//!
//! ## What the agent must be launched with
//!
//! [`MonitorBootstrapLaunch`] is the adapter's share: start the conversation
//! under the pinned id (Claude Code: `--session-id`), and allow the bound
//! command, with any further arguments, under the shell tool whose permission
//! rules the harness applies to it ([`permission_allow_rule`]), so neither the
//! bootstrapped call nor the proxy's re-arm of it (the bound command followed
//! by `--since <id>`) prompts or — non-interactively — is denied.

use std::path::{Path, PathBuf};

use ah_domain_types::monitor_bootstrap::MonitorBootstrapSpec;
use serde::{Deserialize, Serialize};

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
        "notifications".to_string(),
        shell_words::quote(&format!("--session={session}")).into_owned(),
        shell_words::quote(&format!("--database={database}")).into_owned(),
    ]
    .join(" ")
}

/// The monitor bootstrap for a session of the agent `capability` describes,
/// or `None` when the agent has no background stream-watching tool verified
/// for its reported version, or the binding names no organization — in which
/// case the session is not bootstrapped and the proxy forwards its first
/// request untouched.
///
/// `ledger` is where the proxy records the synthesized turn; `None` lets the
/// transparent-capture proxy default it into its capture directory.
/// `conversation_id` is the harness conversation id the launch starts the
/// agent under (module docs, "What the agent must be launched with"); it is
/// recorded only for an agent whose record names its conversation headers.
pub fn monitor_bootstrap_spec(
    capability: &NotificationCapability,
    ah_binary: &Path,
    binding: &HookBinding,
    ledger: Option<PathBuf>,
    conversation_id: Option<String>,
) -> Option<MonitorBootstrapSpec> {
    let StreamTier::Verified {
        tool,
        user_agent_product,
        verified_first,
        verified_last,
        deferral,
        conversation,
        ..
    } = &capability.stream
    else {
        return None;
    };
    // A verified tier implies a reported version (an unreported one does not
    // qualify), but the spec carries it, so it is required here too.
    let agent_version = capability.reported_version.clone()?;
    // A session id is interpreted only inside its organization; a binding
    // that names none cannot tell the proxy whose presence to read.
    let org_id = binding.tenant()?.to_string();
    let conversation = conversation.as_deref().cloned().map(|mut conversation| {
        conversation.pinned_id = conversation_id;
        conversation
    });
    Some(MonitorBootstrapSpec {
        agent: capability.agent.clone(),
        agent_version,
        verified_first: verified_first.clone(),
        verified_last: verified_last.clone(),
        user_agent_product: user_agent_product.clone(),
        tool: tool.clone(),
        tool_deferral: deferral.as_deref().cloned(),
        conversation,
        session_id: binding.session_id().to_string(),
        org_id,
        database: Some(binding.database().to_path_buf()),
        command: monitor_command(ah_binary, binding),
        ledger,
        // The launcher replaces these with the `[notifications]` keys it
        // resolves; the record itself has no say in them.
        rearm: Default::default(),
    })
}

/// What an agent adapter must launch the agent with for the LLM API proxy's
/// first-response monitor bootstrap to work in its harness (module docs, "What
/// the agent must be launched with"). Built from the session's
/// [`MonitorBootstrapSpec`] by [`MonitorBootstrapLaunch::for_spec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorBootstrapLaunch {
    /// The exact command the synthesized stream-watching call runs.
    pub command: String,
    /// The harness conversation id to start the session's conversation under,
    /// when the spec pinned one. An adapter that is handed one **must** start
    /// the conversation under it: the proxy bootstraps only that conversation.
    pub conversation_id: Option<String>,
    /// The shell tool whose permission rules the harness applies to the
    /// stream-watching command (Claude Code: `Bash`), when it applies any: the
    /// adapter allows [`Self::command`], with further arguments, under it, and
    /// nothing else.
    pub permission_tool: Option<String>,
}

impl MonitorBootstrapLaunch {
    /// The launch requirements of `spec`, for an agent whose capability is
    /// `capability`.
    pub fn for_spec(capability: &NotificationCapability, spec: &MonitorBootstrapSpec) -> Self {
        let permission_tool = match &capability.stream {
            StreamTier::Verified {
                permission_tool, ..
            } => permission_tool.clone(),
            _ => None,
        };
        Self {
            command: spec.command.clone(),
            conversation_id: spec
                .conversation
                .as_ref()
                .and_then(|conversation| conversation.pinned_id.clone()),
            permission_tool,
        }
    }

    /// The permission rule that allows the bootstrapped command and the
    /// proxy's re-arm of it, when the harness checks it under a shell tool's
    /// rules ([`permission_allow_rule`]).
    pub fn permission_allow_rule(&self) -> Option<String> {
        self.permission_tool
            .as_deref()
            .map(|tool| permission_allow_rule(tool, &self.command))
    }
}

/// A Claude Code permission rule that allows `command` under `tool`, alone
/// or followed by further arguments: the prefix rule `<tool>(<command>:*)`.
///
/// Claude Code admits under a prefix rule the prefix itself, or the prefix
/// followed by a space and anything (claude-code 2.1.300 bundle: `cMe`
/// recognizes `^(.+):\*$`, and the matcher tests `cmd === prefix ||
/// cmd.startsWith(prefix + " ")`); a compound command is split and each part
/// checked on its own. With the whole bound command as the prefix, the rule
/// admits the proxy's re-arm (`<command> --since <id>`) and nothing that runs
/// another binary or subcommand; an appended second `--session` or
/// `--database` is refused by `ah agent notifications` itself
/// (`specs/Agent-Notification-Channel.md` § "Launching the agent for it").
///
/// The content is escaped exactly as Claude Code serializes a rule (the rule
/// formatter of the claude-code 2.1.272 bundle: `\` → `\\`, `(` → `\(`,
/// `)` → `\)`), which its parser undoes, so a command with parentheses in a
/// path still round-trips. A rule like this belongs in a settings document,
/// not on `--allowedTools`: that flag's list parser ends a rule at the first
/// `)` inside its content.
pub fn permission_allow_rule(tool: &str, command: &str) -> String {
    let content = command.replace('\\', "\\\\").replace('(', "\\(").replace(')', "\\)");
    format!("{tool}({content}:*)")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notification_capability::notification_capability;
    use ah_core::AgentType;
    use ah_test_paths::platform_absolute as absolute;

    /// The daemon database the binding names: a path that needs quoting,
    /// absolute on the platform the tests run on.
    fn database() -> String {
        absolute("/var/lib/ah home/daemon.sqlite")
    }

    fn binding() -> HookBinding {
        HookBinding::new("ses-a b", database())
            .and_then(|binding| binding.with_tenant("org-a"))
            .expect("bindable")
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_command_names_the_session_and_database_and_runs_as_the_sessions_own_reader() {
        let command = monitor_command(Path::new("/opt/ah/bin/ah"), &binding());
        assert_eq!(
            command,
            format!(
                "AH_SESSION_ID='ses-a b' /opt/ah/bin/ah agent notifications '--session=ses-a b' \
                 '--database={}'",
                database()
            )
        );
        let words = shell_words::split(&command).expect("the command is valid shell");
        assert_eq!(words[0], "AH_SESSION_ID=ses-a b");
        assert_eq!(words[5], format!("--database={}", database()));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn only_a_verified_stream_tool_yields_a_bootstrap() {
        let ah = Path::new("/opt/ah/bin/ah");
        let verified = notification_capability(&AgentType::ClaudeCode, Some("2.1.272"));
        let spec = monitor_bootstrap_spec(&verified, ah, &binding(), None, Some("conv-1".into()))
            .expect("verified");
        assert_eq!(spec.validate(), Ok(()));
        assert_eq!(spec.tool.name, "Monitor");
        assert_eq!(spec.session_id, "ses-a b");
        assert_eq!(
            spec.org_id, "org-a",
            "the session's organization travels in the spec"
        );
        assert_eq!(spec.user_agent_product, "claude-cli");
        assert_eq!(spec.command, monitor_command(ah, &binding()));
        let deferral = spec.tool_deferral.as_ref().expect("Monitor is deferred behind tool search");
        assert_eq!(deferral.search_tool, "ToolSearch");
        let conversation = spec.conversation.as_ref().expect("Claude Code names its conversation");
        assert_eq!(conversation.session_header, "x-claude-code-session-id");
        assert_eq!(conversation.subagent_header, "x-claude-code-agent-id");
        assert_eq!(conversation.pinned_id.as_deref(), Some("conv-1"));

        let out_of_range = notification_capability(&AgentType::ClaudeCode, Some("2.1.139"));
        assert_eq!(
            monitor_bootstrap_spec(&out_of_range, ah, &binding(), None, None),
            None
        );
        let no_tool = notification_capability(&AgentType::Codex, Some("0.162.1"));
        assert_eq!(
            monitor_bootstrap_spec(&no_tool, ah, &binding(), None, None),
            None
        );
        let no_org = HookBinding::new("ses-a b", database()).expect("binding");
        assert_eq!(
            monitor_bootstrap_spec(&verified, ah, &no_org, None, None),
            None,
            "a binding without an organization cannot name whose presence to read"
        );
    }

    /// How Claude Code decides that a `Bash` allow rule admits `command`,
    /// transcribed from the claude-code 2.1.300 bundle so the test checks the
    /// rule the harness will actually read: the rule's content is unescaped
    /// (`\(` `\)` `\\`); content ending in `:*` is a **prefix** rule
    /// (`cMe`: `/^(.+):\*$/`), which admits the prefix itself or the prefix
    /// followed by a space and anything (`ZBe`, runs of blanks folded to one
    /// space); content with no unescaped `*` is an **exact** rule. A compound
    /// command is split before matching and is never admitted whole by a
    /// prefix rule, so a suffix such as `; rm -rf ~` is checked as a command of
    /// its own; the commands below are all simple.
    fn claude_code_bash_rule_admits(rule: &str, command: &str) -> bool {
        let content = rule
            .strip_prefix("Bash(")
            .and_then(|rest| rest.strip_suffix(')'))
            .unwrap_or_else(|| panic!("not a Bash rule: {rule}"));
        let mut unescaped = String::new();
        let mut chars = content.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                unescaped.push(chars.next().expect("an escape escapes something"));
            } else {
                unescaped.push(c);
            }
        }
        let fold = |text: &str| {
            text.split([' ', '\t']).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
        };
        match unescaped.strip_suffix(":*") {
            Some(prefix) => {
                let (prefix, command) = (fold(prefix), fold(command));
                command == prefix || command.starts_with(&format!("{prefix} "))
            }
            None => {
                assert!(!unescaped.contains('*'), "a wildcard rule: {rule}");
                unescaped == command
            }
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_launch_allows_the_bound_monitor_command_with_further_arguments_and_nothing_else() {
        let ah = Path::new("/opt/ah (beta)/bin/ah");
        let verified = notification_capability(&AgentType::ClaudeCode, Some("2.1.272"));
        let spec = monitor_bootstrap_spec(&verified, ah, &binding(), None, Some("conv-1".into()))
            .expect("verified");
        let launch = MonitorBootstrapLaunch::for_spec(&verified, &spec);
        assert_eq!(launch.command, spec.command);
        assert_eq!(launch.conversation_id.as_deref(), Some("conv-1"));
        assert_eq!(launch.permission_tool.as_deref(), Some("Bash"));
        let rule = launch.permission_allow_rule().expect("Claude Code checks Monitor under Bash");
        assert_eq!(
            rule,
            format!(
                "Bash(AH_SESSION_ID='ses-a b' '/opt/ah \\(beta\\)/bin/ah' agent notifications \
                 '--session=ses-a b' '--database={}':*)",
                database()
            ),
            "a prefix rule whose prefix is the bound command"
        );
        assert_eq!(
            rule.matches('*').count(),
            1,
            "one prefix wildcard and no other: {rule}"
        );

        // Admitted: the bootstrap's call, and the re-arm's resume from the
        // last delivered event.
        assert!(claude_code_bash_rule_admits(&rule, &spec.command));
        assert!(claude_code_bash_rule_admits(
            &rule,
            &format!("{} --since 42", spec.command)
        ));
        // Not admitted: anything that is not this session's monitor on this
        // database with this binary.
        let other_session = HookBinding::new("ses-other", database())
            .and_then(|binding| binding.with_tenant("org-a"))
            .expect("bindable");
        for (case, command) in [
            (
                "another session's monitor",
                monitor_command(ah, &other_session),
            ),
            (
                "another ah binary",
                monitor_command(Path::new("/tmp/ah"), &binding()),
            ),
            (
                "the bound command glued to more text",
                format!("{}x", spec.command),
            ),
            (
                "another ah subcommand",
                spec.command.replace(" agent notifications ", " agent start "),
            ),
            (
                "a bare ah agent notifications",
                "ah agent notifications --since 42".to_string(),
            ),
            ("anything else", "rm -rf ~".to_string()),
        ] {
            assert!(
                !claude_code_bash_rule_admits(&rule, &command),
                "{case}: {command}"
            );
        }
        assert_eq!(
            permission_allow_rule("Bash", r"a\b"),
            r"Bash(a\\b:*)",
            "a backslash is escaped before the parentheses, as Claude Code does"
        );
    }
}
