// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Adapter-level unit tests for Matrix-Channel M1.
//!
//! Two tests (matching the spec's verification entries):
//!
//! - `matrix_event_parse_message` — parse a sample `/sync` response
//!   containing one room with one `m.room.message` event into the
//!   [`ParsedMatrixEvent`] shape with the right room_id, sender mxid,
//!   body, event_id, msgtype.
//! - `matrix_mention_detection` — table-driven mention detection:
//!   structured `m.mentions.user_ids` wins; body-text scan is the
//!   fallback; unrelated mentions / bare bodies are NOT mentions.

use super::client::{MATRIX_CHANNEL_TYPE, MatrixSyncResponse, RealMatrixApiClient};
use super::events::{ParsedMatrixEvent, parse_sync_response};
use super::mentions::{MentionScan, detect_mention};
use crate::conversational_channel::{
    BodyFormat, ConversationUnit, ConversationalChannel, InboundTransport, InstallationAuthModel,
    MentionResolution, WebhookSignatureScheme,
};

#[test]
fn matrix_event_parse_message() {
    // Sample `/sync` response carrying one joined room with one
    // m.room.message event AND one pending invite.
    let body = serde_json::json!({
        "next_batch": "s12345_67890",
        "rooms": {
            "join": {
                "!room1:test.local": {
                    "timeline": {
                        "events": [
                            {
                                "event_id": "$evt-abc",
                                "type": "m.room.message",
                                "sender": "@alice:test.local",
                                "origin_server_ts": 1_700_000_000_000_i64,
                                "content": {
                                    "msgtype": "m.text",
                                    "body": "@ahbot:test.local hello there",
                                    "format": "org.matrix.custom.html",
                                    "formatted_body": "<b>@ahbot:test.local</b> hello there",
                                    "m.mentions": {
                                        "user_ids": ["@ahbot:test.local"]
                                    }
                                }
                            },
                            {
                                // A non-message event that should be
                                // skipped by the parser.
                                "event_id": "$evt-state",
                                "type": "m.room.topic",
                                "sender": "@alice:test.local",
                                "content": { "topic": "hi" }
                            }
                        ]
                    }
                }
            },
            "invite": {
                "!new_room:test.local": {
                    "invite_state": {
                        "events": [
                            {
                                "type": "m.room.member",
                                "state_key": "@ahbot:test.local",
                                "sender": "@alice:test.local",
                                "content": { "membership": "invite" }
                            }
                        ]
                    }
                }
            }
        }
    });
    let sync: MatrixSyncResponse =
        serde_json::from_value(body).expect("MatrixSyncResponse from value");
    assert_eq!(sync.next_batch, "s12345_67890");

    let (events, invites) = parse_sync_response(&sync);

    assert_eq!(events.len(), 1, "exactly one m.room.message event");
    let evt = &events[0];
    assert_eq!(evt.event_id, "$evt-abc");
    assert_eq!(evt.room_id, "!room1:test.local");
    assert_eq!(evt.sender, "@alice:test.local");
    assert_eq!(evt.body, "@ahbot:test.local hello there");
    assert_eq!(evt.msgtype, "m.text");
    assert_eq!(
        evt.formatted_body,
        "<b>@ahbot:test.local</b> hello there",
        "formatted_body must be carried through when present"
    );
    assert_eq!(
        evt.timestamp, 1_700_000_000,
        "origin_server_ts is milliseconds — divide by 1000"
    );
    assert_eq!(
        evt.mention_user_ids,
        vec!["@ahbot:test.local".to_string()],
        "m.mentions.user_ids must be extracted"
    );
    assert_eq!(evt.channel_type, MATRIX_CHANNEL_TYPE);

    assert_eq!(invites.len(), 1, "one pending invite");
    let inv = &invites[0];
    assert_eq!(inv.room_id, "!new_room:test.local");
    assert_eq!(
        inv.inviter, "@alice:test.local",
        "inviter must be extracted from the m.room.member invite-state event"
    );
}

#[test]
fn matrix_mention_detection() {
    let bot = "@ahbot:test.local";

    // Helper to build a ParsedMatrixEvent quickly.
    fn evt(body: &str, mentions: &[&str]) -> ParsedMatrixEvent {
        ParsedMatrixEvent {
            event_id: "$x".to_string(),
            room_id: "!r:test.local".to_string(),
            sender: "@alice:test.local".to_string(),
            body: body.to_string(),
            formatted_body: String::new(),
            msgtype: "m.text".to_string(),
            timestamp: 0,
            mention_user_ids: mentions.iter().map(|s| (*s).to_string()).collect(),
            channel_type: MATRIX_CHANNEL_TYPE,
            is_dm: false,
        }
    }

    // Body text scan: bot mxid as a substring → BodyText match.
    assert_eq!(
        detect_mention(&evt("@ahbot:test.local hello", &[]), bot),
        Some(MentionScan::BodyText)
    );

    // Structured field: explicit mention → StructuredField match
    // (even when the body doesn't mention the bot at all).
    assert_eq!(
        detect_mention(&evt("hello world", &["@ahbot:test.local"]), bot),
        Some(MentionScan::StructuredField)
    );

    // Structured field wins over body-scan when both fire.
    assert_eq!(
        detect_mention(
            &evt("@ahbot:test.local hi", &["@ahbot:test.local"]),
            bot,
        ),
        Some(MentionScan::StructuredField),
        "structured field is the canonical form and wins"
    );

    // Plain body without the mxid → no mention.
    assert_eq!(detect_mention(&evt("hello bot", &[]), bot), None);

    // Body mentions a DIFFERENT bot → no mention.
    assert_eq!(
        detect_mention(&evt("@otherbot:test.local hi", &[]), bot),
        None,
    );

    // Structured field mentions a different mxid → no mention.
    assert_eq!(
        detect_mention(
            &evt("hello", &["@otherbot:test.local", "@someone:test.local"]),
            bot,
        ),
        None,
    );

    // Empty bot mxid never matches (defensive).
    assert_eq!(detect_mention(&evt("@ahbot:test.local hi", &[]), ""), None);
}

#[test]
fn matrix_conversational_channel_declarations() {
    // Sanity-check that the trait declarations land on the right
    // variants — the dispatcher reads these.  This also exercises the
    // new `BodyFormat::MatrixMessage` and
    // `InstallationAuthModel::AccessToken` variants we added.
    let client = RealMatrixApiClient::new();
    assert_eq!(client.channel_type(), MATRIX_CHANNEL_TYPE);
    assert_eq!(client.conversation_unit(), ConversationUnit::SlidingWindow);
    assert_eq!(client.body_format(), BodyFormat::MatrixMessage);
    assert_eq!(client.auth_model(), InstallationAuthModel::AccessToken);
    assert_eq!(
        client.webhook_signature_scheme(),
        WebhookSignatureScheme::NoWebhook
    );
    assert_eq!(
        client.recommended_inbound_transport(),
        InboundTransport::LongPoll
    );
    match client.mention_resolution() {
        MentionResolution::StructuredField { field_path, .. } => {
            assert_eq!(field_path, "content.m.mentions.user_ids");
        }
        other => panic!("expected StructuredField, got {other:?}"),
    }
}
