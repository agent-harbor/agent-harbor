// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real WebSocket framing for the M2c transport tests.
//!
//! [`encode`] writes server-to-client RFC 6455 frames with tungstenite's own
//! frame codec (`tungstenite` 0.24, the version under the MITM's
//! `tokio-tungstenite` 0.24): every data message fragmented at caller-chosen
//! payload offsets into a first frame and continuation frames, optionally
//! with a ping injected between fragments (RFC 6455 §5.4 lets control frames
//! interleave a fragmented message). [`decode`] reads those bytes back
//! through tungstenite's client-role reader — the code that hands the MITM
//! its `Message`s — delivering the byte stream in chunks split at arbitrary
//! offsets. So every WebSocket message a test feeds the assembler was
//! reassembled by the production WebSocket stack from arbitrarily fragmented
//! frames and arbitrarily split reads.

use std::io::{Read, Write};

use tungstenite::Message;
use tungstenite::protocol::frame::Frame;
use tungstenite::protocol::frame::coding::{Data, OpCode};
use tungstenite::protocol::{Role, WebSocket};

/// Serialize `messages` as server frames. `fragments(index, length)` gives
/// the sorted payload offsets at which data message `index` is split into
/// continuation frames; with `pings`, a ping frame follows every
/// non-final fragment. Control messages are single frames.
pub fn encode(
    messages: &[Message],
    fragments: &mut dyn FnMut(usize, usize) -> Vec<usize>,
    pings: bool,
) -> Vec<u8> {
    let mut wire = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        let (opcode, payload) = match message {
            Message::Text(text) => (Data::Text, text.as_bytes().to_vec()),
            Message::Binary(bytes) => (Data::Binary, bytes.clone()),
            Message::Ping(bytes) => {
                Frame::ping(bytes.clone()).format(&mut wire).expect("ping frame");
                continue;
            }
            Message::Pong(bytes) => {
                Frame::pong(bytes.clone()).format(&mut wire).expect("pong frame");
                continue;
            }
            Message::Close(close) => {
                Frame::close(close.clone()).format(&mut wire).expect("close frame");
                continue;
            }
            Message::Frame(_) => panic!("raw frames are not messages"),
        };
        let mut bounds = fragments(index, payload.len());
        bounds.retain(|&cut| cut > 0 && cut < payload.len());
        bounds.dedup();
        bounds.push(payload.len());
        let mut start = 0;
        for (number, &end) in bounds.iter().enumerate() {
            let last = number + 1 == bounds.len();
            let code = if number == 0 {
                OpCode::Data(opcode)
            } else {
                OpCode::Data(Data::Continue)
            };
            Frame::message(payload[start..end].to_vec(), code, last)
                .format(&mut wire)
                .expect("data frame");
            if pings && !last {
                Frame::ping(format!("p{index}.{number}").into_bytes())
                    .format(&mut wire)
                    .expect("ping frame");
            }
            start = end;
        }
    }
    wire
}

/// A connection whose reads return the bytes up to the next cut and whose
/// writes (tungstenite's automatic pongs) are discarded.
struct ChunkedStream<'a> {
    wire: &'a [u8],
    position: usize,
    cuts: std::slice::Iter<'a, usize>,
    next_cut: usize,
}

impl Read for ChunkedStream<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        while self.next_cut <= self.position && self.next_cut < self.wire.len() {
            self.next_cut = self.cuts.next().copied().unwrap_or(self.wire.len());
        }
        let end = self.next_cut.min(self.wire.len()).min(self.position + buffer.len());
        let count = end - self.position;
        buffer[..count].copy_from_slice(&self.wire[self.position..end]);
        self.position = end;
        Ok(count)
    }
}

impl Write for ChunkedStream<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Read `wire` back as messages through tungstenite's client reader, the
/// bytes arriving in reads split at `cuts` (sorted offsets).
pub fn decode(wire: &[u8], cuts: &[usize]) -> Vec<Message> {
    let stream = ChunkedStream {
        wire,
        position: 0,
        cuts: cuts.iter(),
        next_cut: 0,
    };
    let mut socket = WebSocket::from_raw_socket(stream, Role::Client, None);
    let mut messages = Vec::new();
    loop {
        match socket.read() {
            Ok(message) => messages.push(message),
            // The bytes ran out (or the server's close was answered).
            Err(_) if socket.get_ref().position == wire.len() => return messages,
            Err(error) => panic!("tungstenite rejected the frames: {error}"),
        }
    }
}
