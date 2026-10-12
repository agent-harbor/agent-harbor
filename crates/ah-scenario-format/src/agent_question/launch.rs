// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/// Map the recorded agent's software identifier onto the [`super::QuestionAgent`] whose
/// native-TUI recognizer/driver the question pipe should use.
///
/// The identifier comes from `--agent-software` (the launcher/daemon threads the
/// agent type through for foreground recordings) or, failing that, the wrapped
/// command name (`ah <agent>` / a bare agent binary). Returns `None` when the
/// agent has no native-TUI question recognizer, in which case the pipe stays
/// inert for this recording.
pub fn question_agent_from_software(
    agent_software: Option<&str>,
    command: &str,
    command_args: &[String],
) -> Option<super::QuestionAgent> {
    use super::QuestionAgent;

    // Prefer the explicit agent-software metadata; else sniff the command. When
    // the recorder wraps `ah <agent> …`, the agent name is the first non-flag
    // argument after `ah`.
    let base = std::path::Path::new(command)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(command);
    let candidate = agent_software.map(|s| s.to_string()).or_else(|| {
        if base == "ah" {
            command_args.iter().find(|a| !a.starts_with('-')).cloned()
        } else {
            Some(base.to_string())
        }
    })?;

    // Delegate to the shared name resolver (handles the ACP-wrapper binary names
    // like `codex-acp` / `claude-agent-acp` too), so the recorder's native-TUI
    // question pipe selects the right recognizer regardless of whether the wrapped
    // command is the native or ACP binary.
    let agent = QuestionAgent::from_name(&candidate)?;
    // These launch modes write ordinary output, not an interactive question
    // menu. Explicit agent metadata must not arm the TUI pipe for them.
    let args = command_args
        .iter()
        .map(String::as_str)
        .take_while(|arg| *arg != "--")
        .collect::<Vec<_>>();
    if args.contains(&"--non-interactive")
        || (agent == QuestionAgent::Claude && (args.contains(&"-p") || args.contains(&"--print")))
    {
        return None;
    }
    if agent == QuestionAgent::Codex {
        let mut args = args.into_iter();
        if base == "ah" {
            // Skip the wrapper's agent name, just as in the identity sniff above.
            let _ = args.by_ref().find(|arg| !arg.starts_with('-'));
        }
        while let Some(arg) = args.next() {
            match arg {
                // Skip values of Codex's global options so e.g. a model or
                // profile named `exec` is not mistaken for the subcommand.
                "-m" | "--model" | "-p" | "--profile" | "-c" | "--config" | "-C" | "--cd"
                | "-s" | "--sandbox" | "-a" | "--ask-for-approval" | "-i" | "--image"
                | "--add-dir" | "--enable" | "--disable" | "--local-provider" => {
                    let _ = args.next();
                }
                flag if flag.starts_with('-') => {}
                "exec" | "e" => return None,
                _ => break,
            }
        }
    }
    Some(agent)
}
