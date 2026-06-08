// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! IRC line parser (M1).
//!
//! Implements the wire-format of RFC 1459 / 2812 augmented with the
//! IRCv3 message-tags extension (`@tag1=value1;tag2 :prefix COMMAND
//! params... :trailing`).  Used by the [`super::client`] connection
//! reader to turn each `\r\n`-terminated line into an [`IrcMessage`].
//!
//! ## Grammar (informal)
//!
//! ```text
//! line     = [ "@" tags " " ] [ ":" prefix " " ] command [ params ] [ " :" trailing ] CRLF
//! tags     = tag ( ";" tag )*
//! tag      = key [ "=" escaped-value ]
//! prefix   = nick "!" ident "@" host  /  server-name
//! params   = ( " " middle )*
//! middle   = non-space token (no leading ":")
//! trailing = arbitrary text (may contain spaces)
//! ```
//!
//! Tag values use a small escape table: `\\:` → `;`, `\\s` → ` `,
//! `\\r` → `\r`, `\\n` → `\n`, `\\\\` → `\`.  Unknown escape sequences
//! pass through unchanged (per the IRCv3 spec).

use std::collections::HashMap;

/// One parsed IRC line.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IrcMessage {
    /// IRCv3 tags carried in the leading `@`-block.  Empty when the
    /// line has no tag prefix.  Values are unescaped per the IRCv3
    /// escape table.
    pub tags: HashMap<String, String>,
    /// The optional `:prefix` after the tags.  Carries `nick!ident@host`
    /// for messages from users and the server name for server-issued
    /// numerics.  `None` when the line has no prefix (PING, our own
    /// outbound).
    pub prefix: Option<String>,
    /// IRC command (numeric or word).  Always uppercase ASCII for word
    /// commands; numeric replies (`001`, `433`, ...) preserve their
    /// digit form.
    pub command: String,
    /// Positional parameters.  The trailing parameter (introduced by
    /// ` :`) is the LAST entry in this vec — callers reading e.g.
    /// `PRIVMSG #channel :hello world` get `["#channel", "hello world"]`.
    pub params: Vec<String>,
}

impl IrcMessage {
    /// Parse one `\r\n`-stripped line.  Returns `None` only when the
    /// command field is empty (a completely empty / whitespace line).
    /// All other malformed inputs degrade gracefully — a line with a
    /// `@`-prefix but no command is rejected; a `:prefix` followed by
    /// EOL is rejected; etc.
    pub fn parse(input: &str) -> Option<Self> {
        let trimmed = input.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            return None;
        }

        let mut rest = trimmed;
        let mut msg = IrcMessage::default();

        // 1. Optional IRCv3 tags.
        if let Some(stripped) = rest.strip_prefix('@') {
            let (tags_blob, after) = split_once_space(stripped);
            msg.tags = parse_tags(tags_blob);
            rest = after.trim_start_matches(' ');
        }

        // 2. Optional prefix.
        if let Some(stripped) = rest.strip_prefix(':') {
            let (prefix, after) = split_once_space(stripped);
            if prefix.is_empty() {
                return None;
            }
            msg.prefix = Some(prefix.to_string());
            rest = after.trim_start_matches(' ');
        }

        // 3. Command + params.  The first whitespace-delimited token is
        //    the command; subsequent tokens are params.  A leading `:`
        //    on a param marks the trailing param (rest-of-line).
        if rest.is_empty() {
            return None;
        }
        let (cmd, after) = split_once_space(rest);
        if cmd.is_empty() {
            return None;
        }
        msg.command = cmd.to_string();
        let mut cursor = after.trim_start_matches(' ');
        while !cursor.is_empty() {
            if let Some(trailing) = cursor.strip_prefix(':') {
                msg.params.push(trailing.to_string());
                break;
            }
            let (token, after) = split_once_space(cursor);
            if token.is_empty() {
                break;
            }
            msg.params.push(token.to_string());
            cursor = after.trim_start_matches(' ');
        }
        Some(msg)
    }

    /// Decompose the prefix into `(nick, ident, host)` when it carries
    /// the user-message shape `nick!ident@host`.  Server prefixes (no
    /// `!` and no `@`) return `(prefix, "", "")`.
    pub fn split_user_prefix(&self) -> (String, String, String) {
        let Some(prefix) = self.prefix.as_deref() else {
            return (String::new(), String::new(), String::new());
        };
        let (nick, rest) = match prefix.split_once('!') {
            Some((n, r)) => (n.to_string(), r),
            None => return (prefix.to_string(), String::new(), String::new()),
        };
        let (ident, host) = match rest.split_once('@') {
            Some((i, h)) => (i.to_string(), h.to_string()),
            None => (rest.to_string(), String::new()),
        };
        (nick, ident, host)
    }
}

/// Split `s` at the first ASCII space.  When no space exists the
/// whole string is returned as the head and the tail is empty.
fn split_once_space(s: &str) -> (&str, &str) {
    match s.find(' ') {
        Some(idx) => (&s[..idx], &s[idx + 1..]),
        None => (s, ""),
    }
}

/// Parse an IRCv3 tag blob (`key=value;key2=value2`).  Values are
/// unescaped per the IRCv3 spec.  A key with no `=` has an empty
/// string value.
fn parse_tags(blob: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for piece in blob.split(';') {
        if piece.is_empty() {
            continue;
        }
        let (key, value) = match piece.split_once('=') {
            Some((k, v)) => (k.to_string(), unescape_tag_value(v)),
            None => (piece.to_string(), String::new()),
        };
        if !key.is_empty() {
            out.insert(key, value);
        }
    }
    out
}

/// Unescape an IRCv3 tag value per the spec's table.
fn unescape_tag_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some(':') => out.push(';'),
            Some('s') => out.push(' '),
            Some('r') => out.push('\r'),
            Some('n') => out.push('\n'),
            Some('\\') => out.push('\\'),
            Some(other) => out.push(other),
            None => {} // trailing backslash — drop per spec
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_simple_privmsg() {
        let line = ":alice!alice@host PRIVMSG #channel :hello world\r\n";
        let msg = IrcMessage::parse(line).expect("parse");
        assert_eq!(msg.command, "PRIVMSG");
        assert_eq!(msg.prefix.as_deref(), Some("alice!alice@host"));
        assert_eq!(msg.params, vec!["#channel", "hello world"]);
        let (nick, ident, host) = msg.split_user_prefix();
        assert_eq!(nick, "alice");
        assert_eq!(ident, "alice");
        assert_eq!(host, "host");
    }

    #[test]
    fn parse_with_tags() {
        let line = "@time=2026-06-06T12:00:00.000Z;account=alice :alice!alice@host PRIVMSG #channel :hi\r\n";
        let msg = IrcMessage::parse(line).expect("parse");
        assert_eq!(
            msg.tags.get("time").map(String::as_str),
            Some("2026-06-06T12:00:00.000Z")
        );
        assert_eq!(msg.tags.get("account").map(String::as_str), Some("alice"));
        assert_eq!(msg.command, "PRIVMSG");
        assert_eq!(msg.params, vec!["#channel", "hi"]);
    }

    #[test]
    fn parse_numeric_welcome() {
        let line = ":ergo.test 001 ahbot :Welcome to the network ahbot\r\n";
        let msg = IrcMessage::parse(line).expect("parse");
        assert_eq!(msg.command, "001");
        assert_eq!(msg.params, vec!["ahbot", "Welcome to the network ahbot"]);
    }

    #[test]
    fn parse_ping() {
        let line = "PING :ergo.test\r\n";
        let msg = IrcMessage::parse(line).expect("parse");
        assert_eq!(msg.command, "PING");
        assert_eq!(msg.params, vec!["ergo.test"]);
        assert!(msg.prefix.is_none());
    }

    #[test]
    fn unescape_tag_value_handles_separators() {
        assert_eq!(unescape_tag_value("a\\sb"), "a b");
        assert_eq!(unescape_tag_value("a\\:b"), "a;b");
        assert_eq!(unescape_tag_value("a\\\\b"), "a\\b");
        assert_eq!(unescape_tag_value("trailing\\"), "trailing");
    }

    #[test]
    fn empty_line_returns_none() {
        assert!(IrcMessage::parse("\r\n").is_none());
        assert!(IrcMessage::parse("").is_none());
    }
}
