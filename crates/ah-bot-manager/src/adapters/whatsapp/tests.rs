// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WhatsApp adapter unit tests.

use super::events::{WhatsAppMessageKind, parse_inbound};
use super::session::{DEFAULT_SESSION_WINDOW_SECS, SessionWindowTracker};
use super::signature::{SignatureError, compute_signature, verify_signature};
use super::templates::{TemplateParameter, WhatsAppTemplate};

const TEST_APP_SECRET: &[u8] = b"test-app-secret-for-whatsapp";

fn sample_envelope() -> serde_json::Value {
    serde_json::json!({
        "object": "whatsapp_business_account",
        "entry": [{
            "id": "100200300400500",
            "changes": [{
                "value": {
                    "messaging_product": "whatsapp",
                    "metadata": {
                        "phone_number_id": "PNI_BOT_1",
                        "display_phone_number": "+15551234567",
                    },
                    "contacts": [{
                        "profile": {"name": "Alice"},
                        "wa_id": "14155551234"
                    }],
                    "messages": [{
                        "from": "14155551234",
                        "id": "wamid.ABC",
                        "timestamp": "1700000000",
                        "type": "text",
                        "text": {"body": "hello agent"}
                    }]
                },
                "field": "messages"
            }]
        }]
    })
}

#[test]
fn whatsapp_webhook_signature_verification() {
    let body = serde_json::to_vec(&sample_envelope()).expect("serialize envelope");
    let sig = compute_signature(TEST_APP_SECRET, &body);

    // Happy path — same secret + same body verifies.
    verify_signature(TEST_APP_SECRET, &body, &sig).expect("verify valid signature");

    // Tampered body is rejected.
    let mut tampered = body.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 0x01;
    let err =
        verify_signature(TEST_APP_SECRET, &tampered, &sig).expect_err("tampered body rejected");
    assert_eq!(err, SignatureError::Mismatch);

    // Wrong secret is rejected.
    let err = verify_signature(b"another-secret", &body, &sig).expect_err("wrong secret rejected");
    assert_eq!(err, SignatureError::Mismatch);

    // Missing `sha256=` prefix is rejected as MissingVersionPrefix.
    let no_prefix = sig.strip_prefix("sha256=").unwrap();
    let err =
        verify_signature(TEST_APP_SECRET, &body, no_prefix).expect_err("missing prefix rejected");
    assert_eq!(err, SignatureError::MissingVersionPrefix);

    // Malformed hex (odd length).
    let err =
        verify_signature(TEST_APP_SECRET, &body, "sha256=abc").expect_err("malformed hex rejected");
    assert_eq!(err, SignatureError::Malformed);

    // Empty signature header is rejected.
    let err = verify_signature(TEST_APP_SECRET, &body, "").expect_err("empty header rejected");
    assert_eq!(err, SignatureError::MissingVersionPrefix);
}

#[test]
fn whatsapp_session_window_tracker() {
    // Use a tracker with the production 24h window so we exercise the
    // canonical bounds the spec requires.
    let tracker = SessionWindowTracker::new();
    assert_eq!(tracker.window_secs(), DEFAULT_SESSION_WINDOW_SECS);

    // Unknown sender — never in session.
    assert!(!tracker.is_in_session("14155551234", 0));

    // Record an inbound at t=0.
    tracker.record_inbound("14155551234", 0);
    assert_eq!(tracker.last_inbound("14155551234"), Some(0));

    // t=23h59m — still in session.
    let t_under = 23 * 3_600 + 59 * 60;
    assert!(
        tracker.is_in_session("14155551234", t_under),
        "23h59m after inbound should still be in session"
    );

    // t=24h-1s — boundary, still in session.
    let t_boundary = DEFAULT_SESSION_WINDOW_SECS - 1;
    assert!(
        tracker.is_in_session("14155551234", t_boundary),
        "last second of the window is still in session"
    );

    // t=24h exactly — out of session (strict-less-than bound).
    assert!(
        !tracker.is_in_session("14155551234", DEFAULT_SESSION_WINDOW_SECS),
        "24h exactly is the first second outside the window"
    );

    // t=24h1m — out of session.
    let t_over = 24 * 3_600 + 60;
    assert!(
        !tracker.is_in_session("14155551234", t_over),
        "24h1m after inbound is outside the window"
    );

    // Recording a newer inbound extends the window.
    tracker.record_inbound("14155551234", t_over);
    assert_eq!(tracker.last_inbound("14155551234"), Some(t_over));
    assert!(tracker.is_in_session("14155551234", t_over + 60));

    // Recording an older inbound is a no-op (monotonic by convention).
    tracker.record_inbound("14155551234", 5);
    assert_eq!(tracker.last_inbound("14155551234"), Some(t_over));

    // A different sender has its own state.
    assert!(!tracker.is_in_session("14155557777", 0));
    tracker.record_inbound("14155557777", 100);
    assert!(tracker.is_in_session("14155557777", 200));
}

#[test]
fn whatsapp_template_message_render() {
    let template = WhatsAppTemplate::new(
        "appointment_confirmation",
        "en_US",
        vec![
            TemplateParameter::text("Alice"),
            TemplateParameter::text("June 9, 3:00 PM"),
        ],
    );
    let to = "14155551234";
    let body = template.render(to);

    assert_eq!(
        body["messaging_product"].as_str(),
        Some("whatsapp"),
        "messaging_product is whatsapp"
    );
    assert_eq!(body["to"].as_str(), Some(to));
    assert_eq!(body["type"].as_str(), Some("template"));

    let tpl = &body["template"];
    assert_eq!(tpl["name"].as_str(), Some("appointment_confirmation"));
    assert_eq!(tpl["language"]["code"].as_str(), Some("en_US"));

    let components = tpl["components"].as_array().expect("components is an array");
    assert_eq!(components.len(), 1, "single body component");
    let body_component = &components[0];
    assert_eq!(body_component["type"].as_str(), Some("body"));

    let params = body_component["parameters"].as_array().expect("parameters array");
    assert_eq!(params.len(), 2, "2 parameters");
    assert_eq!(params[0]["type"].as_str(), Some("text"));
    assert_eq!(params[0]["text"].as_str(), Some("Alice"));
    assert_eq!(params[1]["type"].as_str(), Some("text"));
    assert_eq!(params[1]["text"].as_str(), Some("June 9, 3:00 PM"));

    // No-parameter template renders an empty components array — Meta
    // accepts this for header-only / button-only templates.
    let empty = WhatsAppTemplate::new("notice_template", "en_US", vec![]);
    let empty_body = empty.render(to);
    let empty_components =
        empty_body["template"]["components"].as_array().expect("components array");
    assert!(empty_components.is_empty());
}

#[test]
fn whatsapp_inbound_parse_text_message() {
    let envelope = sample_envelope();
    let parsed = parse_inbound(&envelope);
    assert_eq!(parsed.len(), 1);
    let event = &parsed[0];
    assert_eq!(event.business_account_id, "100200300400500");
    assert_eq!(event.phone_number_id, "PNI_BOT_1");
    assert_eq!(event.sender_phone, "14155551234");
    assert_eq!(event.sender_name.as_deref(), Some("Alice"));
    assert_eq!(event.wamid, "wamid.ABC");
    assert_eq!(event.timestamp, 1_700_000_000);
    assert_eq!(event.kind, WhatsAppMessageKind::Text);
    assert_eq!(event.text.as_deref(), Some("hello agent"));
    assert!(event.media_id.is_none());
    assert!(event.interactive_reply_id.is_none());
}

#[test]
fn whatsapp_inbound_parse_skips_status_only_envelope() {
    let envelope = serde_json::json!({
        "object": "whatsapp_business_account",
        "entry": [{
            "id": "100200300400500",
            "changes": [{
                "value": {
                    "messaging_product": "whatsapp",
                    "metadata": {"phone_number_id": "PNI_BOT_1"},
                    "statuses": [{
                        "id": "wamid.DEF",
                        "status": "delivered",
                        "timestamp": "1700000010",
                        "recipient_id": "14155551234",
                    }]
                },
                "field": "messages"
            }]
        }]
    });
    let parsed = parse_inbound(&envelope);
    assert!(
        parsed.is_empty(),
        "status-only envelope produces no messages"
    );
}

#[test]
fn whatsapp_inbound_parse_button_reply() {
    let envelope = serde_json::json!({
        "object": "whatsapp_business_account",
        "entry": [{
            "id": "BIZ",
            "changes": [{
                "value": {
                    "messaging_product": "whatsapp",
                    "metadata": {"phone_number_id": "PNI"},
                    "messages": [{
                        "from": "14155551234",
                        "id": "wamid.XYZ",
                        "timestamp": "1700000200",
                        "type": "interactive",
                        "interactive": {
                            "type": "button_reply",
                            "button_reply": {"id": "bind:abc", "title": "Connect"}
                        }
                    }]
                },
                "field": "messages"
            }]
        }]
    });
    let parsed = parse_inbound(&envelope);
    assert_eq!(parsed.len(), 1);
    let event = &parsed[0];
    assert_eq!(event.kind, WhatsAppMessageKind::Button);
    assert_eq!(event.text.as_deref(), Some("Connect"));
    assert_eq!(event.interactive_reply_id.as_deref(), Some("bind:abc"));
}
