// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WhatsApp Cloud API webhook envelope parser.
//!
//! Meta delivers WhatsApp Business webhooks as JSON envelopes whose
//! top-level shape is fixed:
//!
//! ```json
//! {
//!   "object": "whatsapp_business_account",
//!   "entry": [{
//!     "id": "<business_account_id>",
//!     "changes": [{
//!       "value": {
//!         "messaging_product": "whatsapp",
//!         "metadata": {"phone_number_id": "...", "display_phone_number": "..."},
//!         "contacts": [{"profile": {"name": "Alice"}, "wa_id": "14155551234"}],
//!         "messages": [{
//!           "from": "14155551234",
//!           "id": "wamid.xxx",
//!           "timestamp": "1700000000",
//!           "type": "text",
//!           "text": {"body": "hello agent"}
//!         }]
//!       },
//!       "field": "messages"
//!     }]
//!   }]
//! }
//! ```
//!
//! The unit of inbound interest is the inner `messages[]` array — every
//! entry there is one user-side message we need to dispatch.  The
//! adapter walks the nested `entry[].changes[].value.messages[]`
//! product and yields one [`ParsedWhatsAppEvent`] per message.
//!
//! Statuses (`statuses[]` array under the same `value`) and other
//! event variants are out of scope for M1 — the webhook handler
//! 200-OKs them so Meta does not retry.

use serde_json::Value;

use super::client::WHATSAPP_CHANNEL_TYPE;

/// Kind of WhatsApp inbound message M1 understands.  M1 dispatches
/// `Text`; M2 will wire button + list interactive callbacks into the
/// `/connect`-style onboarding flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhatsAppMessageKind {
    /// Free-form text body — `type: "text"`.
    Text,
    /// Image attachment — `type: "image"`.  M1 records the media id;
    /// M2 wires the download path through the dispatcher.
    Image,
    /// Interactive `button_reply` callback — `type: "interactive"`,
    /// `interactive.type == "button_reply"`.
    Button,
    /// Interactive `list_reply` callback — `type: "interactive"`,
    /// `interactive.type == "list_reply"`.
    List,
    /// Any other message kind (sticker / audio / video / document /
    /// reaction / contacts / location / system).  M1 dispatches a
    /// best-effort `Text` with the raw payload's text representation,
    /// or drops the event when there's no text surface at all.
    Other,
}

/// Parsed WhatsApp inbound message.  One per entry under
/// `entry[].changes[].value.messages[]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedWhatsAppEvent {
    /// Meta's WhatsApp Business Account id (`entry[].id`).  Stable
    /// per business; the install row is keyed by `phone_number_id`,
    /// not this id, but downstream callers may want it for audit.
    pub business_account_id: String,
    /// Phone number id (`changes[].value.metadata.phone_number_id`).
    /// The dispatcher uses this to look up the per-install
    /// configuration.
    pub phone_number_id: String,
    /// Sender's E.164 phone (`messages[].from`, also under
    /// `contacts[].wa_id`).  Used as the platform user id for
    /// bindings.
    pub sender_phone: String,
    /// Sender's display name from `contacts[].profile.name`, if any.
    pub sender_name: Option<String>,
    /// Meta's message id (`messages[].id` — the wamid).  Used as
    /// the canonical dedup key and as the reply-to anchor.
    pub wamid: String,
    /// Unix-seconds timestamp (`messages[].timestamp` — sent as a
    /// numeric-string by Meta).
    pub timestamp: i64,
    /// Kind of message (text / image / button / list / other).
    pub kind: WhatsAppMessageKind,
    /// Free-form text body, populated for `Text` and for the
    /// `title` / `description` of `Button` / `List` interactive
    /// replies.  `None` for media-only events.
    pub text: Option<String>,
    /// Media id, populated for `Image` (and the placeholder `Other`
    /// surface for sticker / video / audio / document).
    pub media_id: Option<String>,
    /// Interactive reply id (e.g. `button_reply.id`,
    /// `list_reply.id`) for downstream dispatcher routing on M2
    /// `/connect`-style flows.
    pub interactive_reply_id: Option<String>,
    /// Channel identifier (`"whatsapp"`).
    pub channel_type: &'static str,
}

/// Walk the outer envelope and yield one [`ParsedWhatsAppEvent`] per
/// inner `messages[]` entry.  Status entries and other non-message
/// callbacks are silently skipped (the caller acknowledges with 200 so
/// Meta does not retry).
///
/// Returns an empty vector when the envelope contains no messages
/// (e.g. a status-only delivery report).
pub fn parse_inbound(raw: &Value) -> Vec<ParsedWhatsAppEvent> {
    let mut out = Vec::new();
    let Some(entries) = raw.get("entry").and_then(Value::as_array) else {
        return out;
    };
    for entry in entries {
        let business_account_id =
            entry.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
        let Some(changes) = entry.get("changes").and_then(Value::as_array) else {
            continue;
        };
        for change in changes {
            // Restrict to the messages `field` — other surfaces
            // (`message_template_status_update`, `account_update`, ...)
            // are out of M1 scope.
            let field = change.get("field").and_then(Value::as_str).unwrap_or("");
            if field != "messages" {
                continue;
            }
            let Some(value) = change.get("value") else {
                continue;
            };
            let phone_number_id = value
                .pointer("/metadata/phone_number_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();

            // Optional contact display-name lookup keyed by wa_id.
            // The webhook envelope ships contacts[] alongside
            // messages[]; the wa_id field links them.
            let contacts = value.get("contacts").and_then(Value::as_array).cloned();

            let Some(messages) = value.get("messages").and_then(Value::as_array) else {
                continue;
            };
            for msg in messages {
                if let Some(parsed) = parse_one_message(
                    &business_account_id,
                    &phone_number_id,
                    msg,
                    contacts.as_deref(),
                ) {
                    out.push(parsed);
                }
            }
        }
    }
    out
}

fn parse_one_message(
    business_account_id: &str,
    phone_number_id: &str,
    msg: &Value,
    contacts: Option<&[Value]>,
) -> Option<ParsedWhatsAppEvent> {
    let sender_phone = msg.get("from").and_then(Value::as_str)?.to_string();
    let wamid = msg.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
    if wamid.is_empty() {
        return None;
    }
    let timestamp = msg
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<i64>().ok())
        .or_else(|| msg.get("timestamp").and_then(Value::as_i64))
        .unwrap_or(0);

    let sender_name = contacts.and_then(|cs| {
        cs.iter()
            .find(|c| c.get("wa_id").and_then(Value::as_str) == Some(sender_phone.as_str()))
            .and_then(|c| c.pointer("/profile/name").and_then(Value::as_str))
            .map(String::from)
    });

    let msg_type = msg.get("type").and_then(Value::as_str).unwrap_or("");
    let (kind, text, media_id, interactive_reply_id) = match msg_type {
        "text" => (
            WhatsAppMessageKind::Text,
            msg.pointer("/text/body").and_then(Value::as_str).map(String::from),
            None,
            None,
        ),
        "image" => (
            WhatsAppMessageKind::Image,
            msg.pointer("/image/caption").and_then(Value::as_str).map(String::from),
            msg.pointer("/image/id").and_then(Value::as_str).map(String::from),
            None,
        ),
        "interactive" => {
            let interactive = msg.get("interactive");
            let itype =
                interactive.and_then(|i| i.get("type")).and_then(Value::as_str).unwrap_or("");
            match itype {
                "button_reply" => {
                    let reply = interactive.and_then(|i| i.get("button_reply"));
                    (
                        WhatsAppMessageKind::Button,
                        reply
                            .and_then(|r| r.get("title"))
                            .and_then(Value::as_str)
                            .map(String::from),
                        None,
                        reply.and_then(|r| r.get("id")).and_then(Value::as_str).map(String::from),
                    )
                }
                "list_reply" => {
                    let reply = interactive.and_then(|i| i.get("list_reply"));
                    (
                        WhatsAppMessageKind::List,
                        reply
                            .and_then(|r| r.get("title"))
                            .and_then(Value::as_str)
                            .map(String::from),
                        None,
                        reply.and_then(|r| r.get("id")).and_then(Value::as_str).map(String::from),
                    )
                }
                _ => (WhatsAppMessageKind::Other, None, None, None),
            }
        }
        _ => {
            // Sticker, audio, video, document, reaction, contacts,
            // location, system — record a best-effort kind so the
            // dispatcher knows the dedup happened.
            let media_id = msg
                .pointer(&format!("/{msg_type}/id"))
                .and_then(Value::as_str)
                .map(String::from);
            (WhatsAppMessageKind::Other, None, media_id, None)
        }
    };

    Some(ParsedWhatsAppEvent {
        business_account_id: business_account_id.to_string(),
        phone_number_id: phone_number_id.to_string(),
        sender_phone,
        sender_name,
        wamid,
        timestamp,
        kind,
        text,
        media_id,
        interactive_reply_id,
        channel_type: WHATSAPP_CHANNEL_TYPE,
    })
}
