// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The CLI launch route of Cursor cloud agents: `grok cloud send --model
//! <model> -m <prompt>` (`specs/Cloud-Environments.md` § Per-service routes,
//! "Launch: Cloud Agents API `POST /v1/agents` or `grok cloud send`";
//! measured on unified `grok 2.0.21`, `specs/3rd-Party-Agents/Cursor-Cloud.md`).
//!
//! It is the route for an account that has a Grok Build / Cursor login but
//! no dashboard API key (the `grok login` bearer is not one). It only
//! launches: following and landing read the agent through the API, which
//! needs the key. `send` needs a git checkout whose branch is on the remote,
//! a trusted folder and a model (2.0.21 answers 404 without `--model`).
//!
//! The agent id is read from the CLI's output as the first `bc-<uuid>`
//! (Cursor's documented agent id form), so no other wording of the output is
//! relied upon. A `grok` without a `cloud` subcommand (the stable line,
//! 1.0.x) is reported as unsupported, naming the version that has it.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use ah_process_output::ReliableOutput as _;

/// The `grok` version that first had `grok cloud send` (Cursor-Cloud.md).
pub const MIN_GROK_CLOUD_VERSION: &str = "2.0.21";

/// Why the CLI launch failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GrokCliError {
    /// The `grok` found has no `cloud` subcommand.
    #[error(
        "{program} has no `cloud` subcommand; Cursor cloud through the CLI needs grok {MIN_GROK_CLOUD_VERSION} or newer (or set CURSOR_API_KEY to use the API)"
    )]
    NoCloudCommand {
        /// The program run.
        program: String,
    },
    /// No model: `grok cloud send` needs one.
    #[error("`grok cloud send` needs a model; set AH_CURSOR_MODEL (for example grok-4.7)")]
    NoModel,
    /// The program could not be started.
    #[error("{program} could not be run: {reason}")]
    Spawn {
        /// The program.
        program: String,
        /// Why.
        reason: String,
    },
    /// It ran and failed.
    #[error("`grok cloud send` failed (exit {status}): {detail}")]
    Failed {
        /// Its exit status (-1 when killed).
        status: i32,
        /// The tail of its error output.
        detail: String,
    },
    /// It succeeded but named no agent.
    #[error("`grok cloud send` named no agent id (bc-<uuid>) in its output")]
    NoAgentId,
}

impl GrokCliError {
    /// The stable code `ah cloud` reports.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoCloudCommand { .. } => "unsupported",
            Self::NoModel => "usage",
            Self::Spawn { .. } | Self::Failed { .. } => "launch_refused",
            Self::NoAgentId => "invalid_response",
        }
    }
}

/// `grok cloud send`, run in a checkout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrokCloudCli {
    /// The `grok` program (a name looked up on `PATH`, or a path).
    pub program: PathBuf,
    /// The checkout it runs in (its branch must be on the remote).
    pub checkout: PathBuf,
}

impl GrokCloudCli {
    /// Launches `prompt` with `model` and answers the agent id.
    pub async fn send(&self, model: Option<&str>, prompt: &str) -> Result<String, GrokCliError> {
        let model = model.map(str::trim).filter(|m| !m.is_empty()).ok_or(GrokCliError::NoModel)?;
        let program_name = self.program.display().to_string();
        let mut command = Command::new(&self.program);
        command
            .args(["cloud", "send", "--model", model, "-m", prompt])
            .current_dir(&self.checkout)
            .stdin(Stdio::null());
        let output = tokio::task::spawn_blocking(move || command.reliable_output())
            .await
            .map_err(|e| GrokCliError::Spawn {
                program: program_name.clone(),
                reason: e.to_string(),
            })?
            .map_err(|e| GrokCliError::Spawn {
                program: program_name.clone(),
                reason: e.to_string(),
            })?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !output.status.success() {
            if lacks_cloud_command(&stderr) {
                return Err(GrokCliError::NoCloudCommand {
                    program: program_name,
                });
            }
            return Err(GrokCliError::Failed {
                status: output.status.code().unwrap_or(-1),
                detail: tail(&stderr, 4),
            });
        }
        find_agent_id(&stdout)
            .or_else(|| find_agent_id(&stderr))
            .ok_or(GrokCliError::NoAgentId)
    }
}

/// Whether clap's error output says `cloud` is not a subcommand (grok 1.0.x
/// answers `error: unexpected argument 'cloud' found`, or with a positional
/// prompt, `'send'`).
fn lacks_cloud_command(stderr: &str) -> bool {
    ["'cloud'", "'send'"].iter().any(|word| {
        stderr.contains(&format!("unexpected argument {word}"))
            || stderr.contains(&format!("unrecognized subcommand {word}"))
    })
}

/// The last `lines` non-empty lines of `text`, joined by ` | ` and cut to 300
/// characters.
fn tail(text: &str, lines: usize) -> String {
    let kept: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let start = kept.len().saturating_sub(lines);
    kept[start..].join(" | ").chars().take(300).collect()
}

/// The first `bc-<uuid>` in `text` (`bc-` and 8-4-4-4-12 hex digits).
pub fn find_agent_id(text: &str) -> Option<String> {
    const GROUPS: [usize; 5] = [8, 4, 4, 4, 12];
    let bytes = text.as_bytes();
    let mut start = 0;
    while let Some(found) = text[start..].find("bc-") {
        let at = start + found;
        // Not the tail of a longer word (`abc-…`).
        let boundary = at == 0 || !bytes[at - 1].is_ascii_alphanumeric();
        let mut i = at + 3;
        let mut ok = boundary;
        for (n, len) in GROUPS.iter().enumerate() {
            if !ok {
                break;
            }
            let end = i + len;
            ok = end <= bytes.len() && bytes[i..end].iter().all(u8::is_ascii_hexdigit);
            i = end;
            if ok && n < GROUPS.len() - 1 {
                ok = bytes.get(i) == Some(&b'-');
                i += 1;
            }
        }
        // Not followed by more of an id.
        if ok && bytes.get(i).is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'-') {
            return Some(text[at..i].to_owned());
        }
        start = at + 3;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_agent_id_is_the_first_bc_uuid() {
        let id = "bc-caeb5905-553e-4dbd-995b-f2df9a483a70";
        assert_eq!(
            find_agent_id(&format!(
                "Launched {id}\nurl https://cursor.com/agents/{id}"
            )),
            Some(id.to_owned())
        );
        assert_eq!(find_agent_id(&format!("agent={id}.")), Some(id.to_owned()));
        assert_eq!(
            find_agent_id("abc-caeb5905-553e-4dbd-995b-f2df9a483a70"),
            None
        );
        assert_eq!(
            find_agent_id("bc-caeb5905-553e-4dbd-995b-f2df9a483a70ff"),
            None
        );
        assert_eq!(find_agent_id("bc-caeb5905-553e-4dbd-995b"), None);
        assert_eq!(find_agent_id("no id"), None);
    }

    #[test]
    fn a_grok_without_cloud_is_recognised() {
        assert!(lacks_cloud_command(
            "error: unexpected argument 'send' found\n\nUsage: grok"
        ));
        assert!(lacks_cloud_command(
            "error: unexpected argument 'cloud' found"
        ));
        assert!(!lacks_cloud_command(
            "error: repository branch is not on the remote"
        ));
    }
}
