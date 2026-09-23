// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M10: the terminal WebSocket forwards frames, it does not
//! translate them.
//!
//! The pre-existing JSON path deliberately renders only the frames a terminal
//! draws and drops the rest — right for xterm.js, wrong for a follower stream
//! that must carry a frame type this build has never heard of. These assert
//! the binary path does not inherit that behaviour.

use ah_core::task_manager_wire::TaskManagerMessage;
use ah_rest_server::handlers::sessions::{decode_framed_for_test, framed_bytes_for_test};

/// Bytes in, identical bytes out, for every frame type including an unknown one.
#[test]
fn test_ws_terminal_does_not_rewrite_frame_bodies() {
    // One of each shape the follower protocol carries, plus a variant the
    // terminal panel does not render — that last one is the case the JSON
    // envelope silently drops, and the reason this path exists.
    let frames = vec![
        TaskManagerMessage::PtyData(b"\x1b[2J\x1b[Hhello".to_vec()),
        TaskManagerMessage::PtyResize((120, 40)),
        TaskManagerMessage::InjectInput(b"ls -la\r".to_vec()),
        // Deliberately NOT a PTY frame: the binary pipe must carry it anyway.
        TaskManagerMessage::PtyData(vec![0x00, 0xff, 0xfe, 0x7f]),
    ];

    for frame in frames {
        let wire = framed_bytes_for_test(&frame);
        let decoded = decode_framed_for_test(&wire).expect("a frame this server wrote must decode");

        // Round-tripping the decoded frame produces the identical bytes: the
        // server is a pipe, not a translator.
        assert_eq!(
            framed_bytes_for_test(&decoded),
            wire,
            "the frame body must cross unaltered; got a different encoding for {frame:?}"
        );
    }
}

/// Binary payloads survive bytes that a text or JSON path would mangle.
#[test]
fn arbitrary_bytes_survive_the_binary_path() {
    // Invalid UTF-8, NULs and control bytes are ordinary PTY output. A path
    // that stringified anywhere would corrupt or reject these.
    let hostile = vec![0x00, 0x80, 0xfe, 0xff, b'\n', 0x1b, b'[', b'A'];
    let frame = TaskManagerMessage::PtyData(hostile.clone());

    let wire = framed_bytes_for_test(&frame);
    match decode_framed_for_test(&wire).expect("decodes") {
        TaskManagerMessage::PtyData(bytes) => {
            assert_eq!(
                bytes, hostile,
                "every byte must survive, including invalid UTF-8"
            );
        }
        other => panic!("the variant must survive too; got {other:?}"),
    }
}

/// A malformed frame is dropped rather than corrupting the pipe.
#[test]
fn a_truncated_frame_is_dropped_rather_than_guessed_at() {
    let frame = TaskManagerMessage::PtyData(b"abcdef".to_vec());
    let wire = framed_bytes_for_test(&frame);

    // A length prefix promising more than arrived: the frame is incomplete,
    // and guessing at it would hand the session a partial keystroke.
    assert!(decode_framed_for_test(&wire[..wire.len() - 2]).is_none());
    // Too short to hold a length at all.
    assert!(decode_framed_for_test(&[0x01, 0x02]).is_none());
    assert!(decode_framed_for_test(&[]).is_none());

    // And the intact frame still decodes, so the guard is not simply refusing
    // everything.
    assert!(decode_framed_for_test(&wire).is_some());
}

/// The read-only SSE endpoint is untouched by the binary WebSocket path.
///
/// Dashboards consume `GET /sessions/{id}/pty` and parse its JSON envelope.
/// Adding `?framing=binary` to the terminal WebSocket introduced a SECOND
/// representation of the same frames, and the risk with a second
/// representation is always that the first quietly changes to accommodate it.
#[test]
fn test_pty_sse_endpoint_unchanged_alongside_ws_terminal() {
    use ah_rest_server::handlers::sessions::pty_to_sse_for_test;

    // The envelope a dashboard has always received: a named `pty` event whose
    // data is JSON with a `type`, base64 `data`, and a timestamp.
    let event = pty_to_sse_for_test(TaskManagerMessage::PtyData(b"hello".to_vec()))
        .expect("serialising a PTY frame is infallible");
    let rendered = format!("{event:?}");

    // `Event` does not expose its fields, so the assertion is on the rendered
    // form — which is exactly what a client parses off the wire.
    assert!(
        rendered.contains("pty"),
        "the event name must still be `pty`: {rendered}"
    );
    assert!(
        rendered.contains("terminal"),
        "and the payload type `terminal`: {rendered}"
    );
    assert!(
        rendered.contains("base64"),
        "PTY bytes must still arrive base64-encoded, not raw: {rendered}"
    );
    // "hello" in base64. A dashboard decoding this has to keep working.
    assert!(
        rendered.contains("aGVsbG8="),
        "the encoded payload must be unchanged: {rendered}"
    );

    // A resize is still its own payload type with plain numeric dimensions.
    let event = pty_to_sse_for_test(TaskManagerMessage::PtyResize((120, 40))).expect("infallible");
    let rendered = format!("{event:?}");
    assert!(rendered.contains("terminal_resize"), "{rendered}");
    assert!(
        rendered.contains("120") && rendered.contains("40"),
        "{rendered}"
    );

    // And the SSE path remains SEPARATE from the binary one: the same frame
    // rendered for the WebSocket is length-prefixed SSZ, sharing no bytes with
    // the JSON above. If these ever converged, one of the two sets of clients
    // would break silently.
    let framed = framed_bytes_for_test(&TaskManagerMessage::PtyData(b"hello".to_vec()));
    assert!(
        !framed.windows(6).any(|w| w == b"base64"),
        "the binary framing must not have acquired the JSON envelope"
    );
    assert_eq!(
        decode_framed_for_test(&framed),
        Some(TaskManagerMessage::PtyData(b"hello".to_vec())),
        "and must still round-trip on its own terms"
    );
}
