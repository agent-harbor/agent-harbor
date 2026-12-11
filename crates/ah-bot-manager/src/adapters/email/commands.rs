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

use super::text::strip_prefix_ignore_ascii_case;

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
    // The Subject is untrusted UTF-8: the prefix comparison must not cut it
    // inside a multi-byte character (audit-mgr #641), so it goes through the
    // char-boundary-safe helper.
    if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "Re:") {
        rest.trim_start()
    } else if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "Fwd:") {
        rest.trim_start()
    } else if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "FW:") {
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

    // ---- audit-mgr #641: untrusted UTF-8 never panics the parser ----

    use crate::adapters::email::text::test_support::{
        AUDIT_641_TEXTS, mail_text, multibyte_char_across_byte, no_panic_config,
    };
    use proptest::prelude::*;

    /// Subjects whose byte 3 or 4 (the cut of `Re:`/`FW:` and of `Fwd:`)
    /// falls inside a character: the audit's named inputs and every
    /// character width at every offset, bare and after leading whitespace
    /// (the parser trims it first).
    fn subjects_cut_inside_a_character() -> Vec<String> {
        let mut subjects: Vec<String> = AUDIT_641_TEXTS.iter().map(|s| s.to_string()).collect();
        subjects.extend(multibyte_char_across_byte(3));
        subjects.extend(multibyte_char_across_byte(4));
        let indented: Vec<String> = subjects.iter().map(|s| format!(" \t{s}")).collect();
        subjects.extend(indented);
        subjects
    }

    #[test]
    fn non_latin_subject_is_not_a_command_and_does_not_panic() {
        for subject in subjects_cut_inside_a_character() {
            assert_eq!(parse_command(&subject, ""), None, "subject {subject:?}");
            assert_eq!(parse_command("", &subject), None, "body {subject:?}");
            assert_eq!(parse_command(&subject, &subject), None, "both {subject:?}");
        }
    }

    #[test]
    fn non_latin_subject_falls_through_to_the_body_command() {
        for subject in subjects_cut_inside_a_character() {
            assert_eq!(
                parse_command(&subject, "/help"),
                Some(ParsedCommand::Help),
                "{subject:?}"
            );
            assert_eq!(
                parse_command(&subject, "\n  /bind tok-1\n"),
                Some(ParsedCommand::Bind {
                    token: "tok-1".to_string()
                }),
                "{subject:?}"
            );
        }
    }

    #[test]
    fn prefixed_command_with_non_latin_argument_parses() {
        for prefix in ["Re:", "RE: ", "Fwd:", "fwd: ", "FW:", "  fw:  "] {
            for token in AUDIT_641_TEXTS.iter().filter(|t| !t.is_empty()) {
                assert_eq!(
                    parse_command(&format!("{prefix}/bind {token}"), ""),
                    Some(ParsedCommand::Bind {
                        token: token.to_string()
                    }),
                    "{prefix:?} {token:?}"
                );
            }
            assert_eq!(
                parse_command(&format!("{prefix}help"), ""),
                Some(ParsedCommand::Help)
            );
            // A prefix followed by non-Latin text is not a command either.
            for text in AUDIT_641_TEXTS {
                assert_eq!(
                    parse_command(&format!("{prefix}{text}"), ""),
                    None,
                    "{prefix:?}"
                );
            }
        }
    }

    /// The verbs and Subject prefixes the parser looks for.
    const COMMAND_WORDS: &[&str] = &[
        "/",
        "bind",
        "bind-project",
        "start",
        "unbind",
        "help",
        "Re:",
        "RE:",
        "Fwd:",
        "FW:",
        ":",
        "tok",
    ];

    proptest! {
        #![proptest_config(no_panic_config())]

        /// No Subject or body panics the parser, and a parsed token is
        /// always non-empty text taken from the message.
        #[test]
        fn parse_command_never_panics(
            subject in mail_text(COMMAND_WORDS),
            body in mail_text(COMMAND_WORDS),
        ) {
            match parse_command(&subject, &body) {
                Some(ParsedCommand::Bind { token } | ParsedCommand::BindProject { token }) => {
                    prop_assert!(!token.is_empty());
                    prop_assert!(subject.contains(&token) || body.contains(&token));
                }
                Some(ParsedCommand::Unbind | ParsedCommand::Help) | None => {}
            }
        }

        #[test]
        fn parse_command_never_panics_on_arbitrary_text(
            subject in any::<String>(),
            body in any::<String>(),
        ) {
            let _ = parse_command(&subject, &body);
        }
    }
}
