// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Subject + first-body-line slash-command parser for the Email
//! dispatcher (Email-Channel M2).
//!
//! ## Grammar
//!
//! A command appears in either the Subject header or the first
//! non-empty line of the text/plain body, in one of these shapes
//! (case-insensitive):
//!
//! ```text
//! /<verb> [argument]
//!  <verb> [argument]      (mail clients sometimes strip leading `/`)
//! <verb>: [argument]       (Outlook variant — verb followed by colon)
//! <verb> [argument]        (bare verb with no punctuation)
//! ```
//!
//! Recognized verbs (M2):
//! - `bind <token>` — consume a user-bind start token; insert a
//!   `chat_user_bindings` row.
//! - `bind-project <token>` — consume a project-bind token; insert a
//!   `chat_project_bindings` row keyed by the sender's address.
//! - `start <token>` — alias for `bind`.
//! - `unbind` — revoke the sender's current `chat_user_bindings` row.
//! - `help` — reply with a static help text.
//!
//! Anything else is ignored — the message falls through to the normal
//! invocation path.
//!
//! The parser tolerates whitespace, mixed case, leading slash, leading
//! colon, and the common Subject prefixes ("Re: ", "Fwd: ") so a reply
//! to the onboarding-instructions email still parses cleanly.

use std::fmt;

/// Parsed command + optional argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedCommand {
    /// `/bind <token>` or `/start <token>`.
    Bind {
        /// The raw JWT lifted off the subject / body.
        token: String,
    },
    /// `/bind-project <token>`.
    BindProject {
        /// The raw project-bind JWT lifted off the subject / body.
        token: String,
    },
    /// `/unbind` — revoke the sender's binding.
    Unbind,
    /// `/help` — reply with a help message.
    Help,
}

impl fmt::Display for ParsedCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bind { .. } => write!(f, "/bind"),
            Self::BindProject { .. } => write!(f, "/bind-project"),
            Self::Unbind => write!(f, "/unbind"),
            Self::Help => write!(f, "/help"),
        }
    }
}

/// Scan `subject` and `body` for a recognized command.  Subject takes
/// precedence over body — Outlook + iOS Mail commonly drop the body
/// when the user taps the mailto: link in the onboarding instructions,
/// so the Subject-line variant is the production hot path.
///
/// Returns `None` when no recognized command appears in either location.
pub fn parse_command(subject: &str, body: &str) -> Option<ParsedCommand> {
    if let Some(cmd) = parse_line(strip_subject_prefixes(subject)) {
        return Some(cmd);
    }
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(cmd) = parse_line(trimmed) {
            return Some(cmd);
        }
        // Only inspect the first non-empty body line so we don't
        // accidentally pick up `/bind` text in a quoted reply chain.
        break;
    }
    None
}

/// Strip "Re:", "RE:", "Fwd:", "FWD:" prefixes (one level only) from
/// the subject before command-parsing.  Mail clients add these on the
/// user's reply, and we want `Subject: Re: /bind <token>` to parse as
/// a bind command.
fn strip_subject_prefixes(subject: &str) -> &str {
    let trimmed = subject.trim_start();
    if let Some(rest) = strip_ci(trimmed, "Re:") {
        rest.trim_start()
    } else if let Some(rest) = strip_ci(trimmed, "Fwd:") {
        rest.trim_start()
    } else if let Some(rest) = strip_ci(trimmed, "FW:") {
        rest.trim_start()
    } else {
        trimmed
    }
}

/// Parse one line as a command.  Returns `None` when it doesn't match
/// any recognized verb shape.
fn parse_line(line: &str) -> Option<ParsedCommand> {
    let line = line.trim();
    // Strip a leading `/` if present (mail clients strip it sometimes,
    // sometimes not — accept both).
    let body = line.strip_prefix('/').unwrap_or(line);
    let body = body.trim();
    if body.is_empty() {
        return None;
    }

    // Split into verb + argument.  Outlook's "verb:" shape is handled
    // by stripping a single trailing `:` from the verb token.
    let mut parts = body.splitn(2, char::is_whitespace);
    let raw_verb = parts.next().unwrap_or("");
    let arg = parts.next().unwrap_or("").trim();

    let verb = raw_verb.trim_end_matches(':').to_ascii_lowercase();

    match verb.as_str() {
        "bind" | "start" => {
            if arg.is_empty() {
                return None;
            }
            Some(ParsedCommand::Bind {
                token: arg.to_string(),
            })
        }
        "bind-project" | "bind_project" | "bindproject" => {
            if arg.is_empty() {
                return None;
            }
            Some(ParsedCommand::BindProject {
                token: arg.to_string(),
            })
        }
        "unbind" => Some(ParsedCommand::Unbind),
        "help" => Some(ParsedCommand::Help),
        _ => None,
    }
}

/// Case-insensitive prefix strip.
fn strip_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() < prefix.len() {
        return None;
    }
    if s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bind_command_in_subject() {
        let cmd = parse_command("/bind abc123", "").unwrap();
        assert_eq!(
            cmd,
            ParsedCommand::Bind {
                token: "abc123".to_string()
            }
        );
    }

    #[test]
    fn bind_command_without_leading_slash() {
        let cmd = parse_command("bind abc123", "").unwrap();
        assert_eq!(
            cmd,
            ParsedCommand::Bind {
                token: "abc123".to_string()
            }
        );
    }

    #[test]
    fn bind_command_outlook_colon_variant() {
        let cmd = parse_command("Bind: abc123", "").unwrap();
        assert_eq!(
            cmd,
            ParsedCommand::Bind {
                token: "abc123".to_string()
            }
        );
    }

    #[test]
    fn bind_command_in_body_when_subject_unrelated() {
        let cmd = parse_command("Hello", "/bind tok-1").unwrap();
        assert_eq!(
            cmd,
            ParsedCommand::Bind {
                token: "tok-1".to_string()
            }
        );
    }

    #[test]
    fn re_prefix_is_stripped() {
        let cmd = parse_command("Re: /bind abc", "").unwrap();
        assert_eq!(
            cmd,
            ParsedCommand::Bind {
                token: "abc".to_string()
            }
        );
    }

    #[test]
    fn bind_project_command() {
        let cmd = parse_command("/bind-project xyz", "").unwrap();
        assert_eq!(
            cmd,
            ParsedCommand::BindProject {
                token: "xyz".to_string()
            }
        );
    }

    #[test]
    fn unbind_command() {
        assert_eq!(parse_command("/unbind", "").unwrap(), ParsedCommand::Unbind);
        assert_eq!(parse_command("unbind", "").unwrap(), ParsedCommand::Unbind);
    }

    #[test]
    fn help_command() {
        assert_eq!(parse_command("/help", "").unwrap(), ParsedCommand::Help);
    }

    #[test]
    fn regular_message_returns_none() {
        assert!(parse_command("Hello agent", "please help me with foo").is_none());
    }

    #[test]
    fn quoted_reply_below_first_line_is_ignored() {
        // The /bind appears in a quoted reply chain (second body line);
        // we only inspect the first non-empty line.
        let body = "hi there\n\n> /bind abc";
        assert!(parse_command("Re: hello", body).is_none());
    }

    /// `Display` renders a command as its canonical slash verb and never
    /// includes the bind token, so a parsed command can be logged or echoed
    /// back to the sender without leaking the single-use JWT it carries.
    #[test]
    fn display_renders_the_verb_without_the_token() {
        let cases = [
            (
                ParsedCommand::Bind {
                    token: "secret-user-bind-jwt".to_string(),
                },
                "/bind",
            ),
            (
                ParsedCommand::BindProject {
                    token: "secret-project-bind-jwt".to_string(),
                },
                "/bind-project",
            ),
            (ParsedCommand::Unbind, "/unbind"),
            (ParsedCommand::Help, "/help"),
        ];
        for (cmd, expected) in cases {
            let rendered = cmd.to_string();
            assert_eq!(rendered, expected, "Display of {cmd:?}");
            assert!(
                !rendered.contains("secret"),
                "Display must not include the token: {rendered:?}"
            );
        }
    }

    /// The first body line is still parsed when the Subject is empty or
    /// shorter than the `Re:` / `Fwd:` / `FW:` prefixes the Subject stripper
    /// looks for (mail clients that drop the Subject send exactly that).
    #[test]
    fn body_command_found_when_subject_is_empty_or_shorter_than_a_prefix() {
        assert_eq!(parse_command("", "/help"), Some(ParsedCommand::Help));
        assert_eq!(parse_command("Hi", "/unbind"), Some(ParsedCommand::Unbind));
        assert_eq!(
            parse_command("Re", "bind tok-2"),
            Some(ParsedCommand::Bind {
                token: "tok-2".to_string()
            })
        );
    }
}
