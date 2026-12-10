// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shape of a session id, checked where an id received from elsewhere —
//! a server's session listing, a device's registration — is about to name
//! something outside Agent Harbor's own stores: a terminal multiplexer's
//! window (`ah-attach-<id>`), a pane's command line, a line printed to the
//! user's terminal.
//!
//! An id there is a server's word: `ah session attach --running` places a
//! window for every id a server lists. A multiplexer reads its own syntax in a window
//! name or a typed command — tmux runs `#(cmd)` in a window name (#354), GNU
//! screen types `^M` as Enter (#355) — so an id is accepted only when it is
//! made of characters none of them treats specially.
//!
//! The alphabet is the one every session id Agent Harbor generates is made
//! of: UUIDs (`ah task`, the REST server, the TUI), `<uuid>-<n>` for several
//! agents of one launch, `<run>.<reviewer>` for `ah review`'s children, and
//! `vm-session-<vm name>-<uuid>` for VM launches (up to about 90 characters).
//! It is the alphabet of [`crate::session_handle`]'s names and of the
//! dashboard wire's ids without `:`, which tmux's window listing
//! (`#S:#I:#W`) uses as its separator.

use std::fmt;

/// The longest session id accepted, in bytes (every character is ASCII).
pub const MAX_SESSION_ID_LEN: usize = 128;

/// A refused session id. Its message quotes the id escaped and shortened,
/// so printing it cannot carry the id's control characters or its length
/// to the user's terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidSessionId {
    preview: String,
}

impl fmt::Display for InvalidSessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} is not a valid session id (1 to {MAX_SESSION_ID_LEN} ASCII letters, digits, \
             `.`, `_` and `-`, starting with a letter or a digit)",
            self.preview
        )
    }
}

impl std::error::Error for InvalidSessionId {}

/// Whether `id` is shaped like a session id: 1 to [`MAX_SESSION_ID_LEN`]
/// ASCII letters, digits, `.`, `_` and `-`, starting with a letter or a
/// digit (so it is never read as a command-line flag, a hidden file or a
/// path, `.` and `..` included).
pub fn is_valid_session_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_SESSION_ID_LEN
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

/// [`is_valid_session_id`], as a `Result` whose error names the id safely.
pub fn validate_session_id(id: &str) -> Result<(), InvalidSessionId> {
    if is_valid_session_id(id) {
        return Ok(());
    }
    // `{:?}` escapes control characters; 32 characters identify the id.
    const PREVIEW_CHARS: usize = 32;
    let shown: String = id.chars().take(PREVIEW_CHARS).collect();
    let preview = if id.chars().nth(PREVIEW_CHARS).is_some() {
        format!("{shown:?}… ({} bytes)", id.len())
    } else {
        format!("{shown:?}")
    };
    Err(InvalidSessionId { preview })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every kind of id Agent Harbor generates is accepted.
    #[test]
    fn generated_session_ids_are_valid() {
        let vm = format!(
            "vm-session-ah-agent-{}-0b6f5f8e-3d0e-4a8e-9c55-1f2b3c4d5e6f",
            "a".repeat(32)
        );
        for id in [
            "0b6f5f8e-3d0e-4a8e-9c55-1f2b3c4d5e6f",
            "0b6f5f8e-3d0e-4a8e-9c55-1f2b3c4d5e6f-2",
            "0b6f5f8e-3d0e-4a8e-9c55-1f2b3c4d5e6f-2-1",
            "0b6f5f8e-3d0e-4a8e-9c55-1f2b3c4d5e6f.security-execution-boundaries",
            &vm,
            "01HZY3ZK9Q7W8E4R5T6Y7U8I9O",
            "s1",
            "S_1",
            "a",
            &"a".repeat(MAX_SESSION_ID_LEN),
        ] {
            assert!(is_valid_session_id(id), "{id:?} must be accepted");
            assert_eq!(validate_session_id(id), Ok(()), "{id:?}");
        }
    }

    /// Anything a multiplexer, a shell or a terminal reads specially is
    /// refused: tmux formats (`#`), screen's `^X`/`$VAR`/backslash
    /// substitution, control characters, quotes, separators, whitespace, and
    /// ids that look like a flag or a path.
    #[test]
    fn ids_with_special_characters_are_refused() {
        let long = "a".repeat(MAX_SESSION_ID_LEN + 1);
        for id in [
            "",
            "s1#(touch m)",
            "#{session_name}",
            "a#b",
            "x^Ush${IFS}evil.sh^M",
            "a^b",
            "a$HOME",
            "a\\b",
            "a\u{15}b",
            "a\rb",
            "a\nb",
            "a\u{1b}]0;t\u{7}",
            "a b",
            "a\tb",
            "a'b",
            "a\"b",
            "a;b",
            "a`b`",
            "a:b",
            "a/b",
            "a~b",
            "a@b",
            "-flag",
            ".hidden",
            ".",
            "..",
            "_x",
            "é",
            &long,
        ] {
            assert!(!is_valid_session_id(id), "{id:?} must be refused");
            assert!(validate_session_id(id).is_err(), "{id:?}");
        }
    }

    /// The error quotes the id escaped and cut short, so printing it neither
    /// reaches the terminal as control characters nor floods it.
    #[test]
    fn the_error_quotes_the_id_safely() {
        let message = validate_session_id("a\u{1b}]0;x\u{7}#(evil)").unwrap_err().to_string();
        assert!(
            !message.contains('\u{1b}') && !message.contains('\u{7}'),
            "{message:?}"
        );
        assert!(message.contains(r"\u{1b}"), "{message:?}");

        let message = validate_session_id(&"#".repeat(10_000)).unwrap_err().to_string();
        assert!(message.len() < 300, "{} bytes: {message:?}", message.len());
        assert!(message.contains("10000 bytes"), "{message:?}");
    }
}
