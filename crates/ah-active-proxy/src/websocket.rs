// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WebSocket messages: the message source and the message sink.
//!
//! The one provider wire that Agent Harbor's agents speak over WebSocket is
//! OpenAI Responses as Codex uses it (`responses_websockets` and
//! `responses_websockets_v2`, `crates/ah-agents/src/codex.rs`): the client
//! sends `{"type": "response.create", ...}` as a text message, and the
//! server answers with one Responses streaming event per text message —
//! the same JSON as an SSE `data:` payload, without SSE framing or
//! `[DONE]` — up to `response.completed` (or `response.incomplete`,
//! `response.failed`, `error`); several responses follow one another on one
//! connection (`handle_openai_responses_websocket` in
//! `crates/llm-api-proxy/src/main.rs` serves exactly this shape, and the
//! MITM's `proxy_http11_websocket` relays it). No recorded capture exists in
//! the repository; the fixtures reconstruct this documented shape.
//!
//! The MITM relays `tokio_tungstenite::tungstenite::Message` values, which
//! the tungstenite reader has already reassembled from RFC 6455 frames
//! (continuation frames, interleaved control frames, masking), so message
//! fragmentation never reaches the proxy loop. The source therefore takes
//! one complete [`Message`]: a text or binary message is one event frame
//! (the same decoders as SSE), ping and pong are control frames that carry
//! nothing, and a close message ends the connection. The MITM forwards no
//! `Sec-WebSocket-Extensions`, so no `permessage-deflate` payload ever
//! reaches it.
//!
//! The sink turns each released frame back into one message of the same
//! kind. An unchanged message keeps its exact payload bytes and opcode; a
//! re-encoded event is one unfragmented message of the same opcode (RFC 6455
//! §5.4 lets an intermediary choose the fragmentation of a message it
//! re-sends; tungstenite sends every message as one frame).

use std::borrow::Cow;
use std::time::Instant;

use tungstenite::Message;
use tungstenite::protocol::CloseFrame;
use tungstenite::protocol::frame::coding::CloseCode;

use crate::assembler::ItemAssembler;
use crate::event::{AssemblyEvent, FrameCarrier, MessageKind};
use crate::rewriter::ReleasedFrame;

/// The kind and payload of a message, or `None` for
/// [`Message::Frame`], which a WebSocket reader never yields. A close
/// message's payload is its RFC 6455 §5.5.1 body: the status code in network
/// byte order followed by the UTF-8 reason, or nothing.
pub fn message_payload(message: &Message) -> Option<(MessageKind, Cow<'_, [u8]>)> {
    Some(match message {
        Message::Text(text) => (MessageKind::Text, Cow::Borrowed(text.as_bytes())),
        Message::Binary(bytes) => (MessageKind::Binary, Cow::Borrowed(bytes.as_slice())),
        Message::Ping(bytes) => (MessageKind::Ping, Cow::Borrowed(bytes.as_slice())),
        Message::Pong(bytes) => (MessageKind::Pong, Cow::Borrowed(bytes.as_slice())),
        Message::Close(None) => (MessageKind::Close, Cow::Borrowed(&[][..])),
        Message::Close(Some(frame)) => {
            let mut body = u16::from(frame.code).to_be_bytes().to_vec();
            body.extend_from_slice(frame.reason.as_bytes());
            (MessageKind::Close, Cow::Owned(body))
        }
        Message::Frame(_) => return None,
    })
}

/// Build the message of `kind` carrying `payload`. A text payload that is
/// not UTF-8 (which a text message's frame never has) is sent as binary
/// rather than altered.
pub fn message_of(kind: MessageKind, payload: &[u8]) -> Message {
    match kind {
        MessageKind::Text => match std::str::from_utf8(payload) {
            Ok(text) => Message::Text(text.to_owned()),
            Err(_) => Message::Binary(payload.to_vec()),
        },
        MessageKind::Binary => Message::Binary(payload.to_vec()),
        MessageKind::Ping => Message::Ping(payload.to_vec()),
        MessageKind::Pong => Message::Pong(payload.to_vec()),
        MessageKind::Close => match payload {
            [high, low, reason @ ..] => Message::Close(Some(CloseFrame {
                code: CloseCode::from(u16::from_be_bytes([*high, *low])),
                reason: Cow::Owned(String::from_utf8_lossy(reason).into_owned()),
            })),
            _ => Message::Close(None),
        },
    }
}

impl ItemAssembler {
    /// Consume one complete WebSocket message received at `now`. Returns
    /// `None` for [`Message::Frame`], which a reader never yields.
    pub fn push_websocket(
        &mut self,
        message: &Message,
        now: Instant,
    ) -> Option<Vec<AssemblyEvent>> {
        let (kind, payload) = message_payload(message)?;
        Some(self.push_message(kind, &payload, now))
    }
}

impl ReleasedFrame {
    /// The WebSocket message to send for a frame of a WebSocket response;
    /// `None` for a frame of a byte-stream body.
    pub fn to_message(&self) -> Option<Message> {
        match self.carrier {
            FrameCarrier::Message(kind) => Some(message_of(kind, &self.bytes)),
            FrameCarrier::Body => None,
        }
    }
}
