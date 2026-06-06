// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! IRC-Channel M1 adapter unit tests.

use super::protocol::IrcMessage;
use super::sasl::build_sasl_plain_payload;
use base64::Engine;

#[test]
fn irc_message_parse_privmsg_with_tags() {
    let line = "@time=2026-06-06T12:00:00.000Z;account=alice :alice!alice@host PRIVMSG #channel :hello world\r\n";
    let msg = IrcMessage::parse(line).expect("parse");
    assert_eq!(msg.command, "PRIVMSG");
    assert_eq!(msg.prefix.as_deref(), Some("alice!alice@host"));
    assert_eq!(msg.params, vec!["#channel", "hello world"]);
    assert_eq!(
        msg.tags.get("time").map(String::as_str),
        Some("2026-06-06T12:00:00.000Z"),
        "the IRCv3 `time` tag round-trips verbatim"
    );
    assert_eq!(
        msg.tags.get("account").map(String::as_str),
        Some("alice"),
        "the IRCv3 `account` tag round-trips verbatim"
    );
    let (nick, ident, host) = msg.split_user_prefix();
    assert_eq!(nick, "alice");
    assert_eq!(ident, "alice");
    assert_eq!(host, "host");
}

#[test]
fn irc_sasl_plain_round_trip() {
    let payload = build_sasl_plain_payload("alice", "secret");
    let decoded = base64::engine::general_purpose::STANDARD.decode(&payload).expect("decode");
    assert_eq!(
        decoded, b"\0alice\0secret",
        "SASL PLAIN payload is base64 of \\0<authcid>\\0<password> (RFC 4616)"
    );
}
