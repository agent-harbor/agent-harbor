// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M9: the two rules a shared PTY attachment must not get wrong.

use ah_passthrough_protocol::FollowerToServer;
use ah_passthrough_protocol::attach::{
    AttachErrCode, AttachMode, AttachRegistry, BacklogRequest, Viewport,
};

fn viewport(cols: u16, rows: u16) -> Viewport {
    Viewport { cols, rows }
}

/// The PTY is sized to the smallest attached viewport, and a detach may grow it.
#[test]
fn test_attach_pty_sizes_to_smallest_viewport() {
    let mut registry = AttachRegistry::new();

    let (wide, size) = registry.attach(AttachMode::ReadWrite, viewport(200, 50));
    assert_eq!(size, viewport(200, 50));

    // A smaller client joins and the PTY shrinks to it, so neither sees a
    // truncated screen.
    let (narrow, size) = registry.attach(AttachMode::ReadOnly, viewport(80, 24));
    assert_eq!(size, viewport(80, 24), "the smallest viewport wins");

    // The minimum is per DIMENSION, not per client: a tall-narrow and a
    // short-wide viewport together constrain both axes.
    let (tall, size) = registry.attach(AttachMode::ReadWrite, viewport(300, 20));
    assert_eq!(
        size,
        viewport(80, 20),
        "cols from one client, rows from another"
    );

    // A client resizing its own window renegotiates.
    let size = registry.resize(narrow, viewport(120, 40)).expect("still attached");
    assert_eq!(size, viewport(120, 20));

    // Detaching the constraining client GROWS the PTY back. This is the half a
    // shrink-only implementation gets wrong, because it never looks worse on
    // screen — it just leaves everyone in a small window forever.
    let size = registry.detach(tall).expect("two remain");
    assert_eq!(
        size,
        viewport(120, 40),
        "a detach must recompute, not only shrink"
    );

    let size = registry.detach(narrow).expect("one remains");
    assert_eq!(
        size,
        viewport(200, 50),
        "back to the last attachment's own size"
    );

    assert_eq!(
        registry.detach(wide),
        None,
        "nothing attached, nothing to negotiate"
    );
    assert!(registry.is_empty());
}

/// A viewport of zero is not a size, and must not collapse the shared PTY.
#[test]
fn a_zero_viewport_does_not_blank_the_screen_for_everyone() {
    let mut registry = AttachRegistry::new();
    registry.attach(AttachMode::ReadWrite, viewport(100, 30));

    // A client that has not learned its size yet reports zero. Taking that as
    // the minimum would size the shared PTY to nothing for everybody.
    let (_, size) = registry.attach(AttachMode::ReadOnly, viewport(0, 0));
    assert_eq!(
        size,
        viewport(100, 30),
        "an unstated size must not win the minimum"
    );
}

/// Keystrokes from a read-only stream never reach the PTY.
#[test]
fn test_executor_drops_keystrokes_on_read_only_stream() {
    let mut registry = AttachRegistry::new();
    let (writer, _) = registry.attach(AttachMode::ReadWrite, viewport(80, 24));
    let (viewer, _) = registry.attach(AttachMode::ReadOnly, viewport(80, 24));

    let keystrokes = FollowerToServer::Keystrokes(b"rm -rf /\r".to_vec());

    // The point of enforcing HERE is that this frame arrives having already
    // passed whatever the server does or does not do. A test that exercised
    // only the server-side filter would pass with this check deleted.
    assert!(
        registry.admits(writer, &keystrokes),
        "a read-write attachment may type"
    );
    assert!(
        !registry.admits(viewer, &keystrokes),
        "a read-only attachment's keystrokes must be dropped here, not merely at the edge"
    );

    // A viewer may still describe its own window: refusing that would show it
    // a truncated screen while changing nothing for anyone else.
    let resize = FollowerToServer::Resize { cols: 80, rows: 24 };
    assert!(
        registry.admits(viewer, &resize),
        "a viewer may report its own size"
    );
    assert!(registry.admits(viewer, &FollowerToServer::Ping(1)));

    // Frames from a dropped stream are late and reach nothing.
    registry.detach(viewer);
    assert!(
        !registry.admits(viewer, &resize),
        "frames from a dropped stream are late"
    );
    assert!(!registry.admits(viewer, &keystrokes));

    // And the detach did not disturb the writer's grant.
    assert!(registry.admits(writer, &keystrokes));
}

/// The refusal codes are the ones the spec names, spelled the way a client matches.
#[test]
fn attach_errors_use_their_documented_spellings() {
    assert_eq!(AttachErrCode::SessionNotFound.as_str(), "session_not_found");
    assert_eq!(AttachErrCode::NoLiveExecution.as_str(), "no_live_execution");
    assert_eq!(AttachErrCode::AlreadyTerminal.as_str(), "already_terminal");

    // The default paints the visible screen rather than starting blank.
    assert_eq!(BacklogRequest::default(), BacklogRequest::FromLastClear);
}

// ---------------------------------------------------------------------------
// Backlog replay and output fan-out
// ---------------------------------------------------------------------------

use ah_passthrough_protocol::attach::backlog_slice;

/// Each backlog request delivers its documented extent.
#[test]
fn backlog_requests_deliver_their_documented_extent() {
    // A session that painted, cleared, then painted again. What is ON SCREEN
    // is only what follows the clear.
    let buffered = b"old scrollback\x1b[2Jcurrent screen".to_vec();

    // FromLastClear: exactly the visible screen, and no more. Replaying the
    // pre-clear text would paint the terminal with content the user already
    // scrolled past.
    assert_eq!(
        backlog_slice(&buffered, BacklogRequest::FromLastClear),
        b"\x1b[2Jcurrent screen",
        "the clear itself is replayed too, or the terminal keeps what was there"
    );

    // None: nothing, for a client that only wants live output.
    assert!(backlog_slice(&buffered, BacklogRequest::None).is_empty());

    // Bytes(n): the last n bytes, and a request larger than the buffer yields
    // the whole buffer rather than failing.
    assert_eq!(
        backlog_slice(&buffered, BacklogRequest::Bytes(6)),
        b"screen"
    );
    assert_eq!(
        backlog_slice(&buffered, BacklogRequest::Bytes(10_000)),
        &buffered[..]
    );
    assert!(backlog_slice(&buffered, BacklogRequest::Bytes(0)).is_empty());
}

/// A session that never cleared replays everything it has.
#[test]
fn a_session_that_never_cleared_replays_its_whole_buffer() {
    let buffered = b"line one\r\nline two\r\n".to_vec();
    // Guessing at a window would leave the terminal painted with a fragment,
    // which looks like corruption rather than like history.
    assert_eq!(
        backlog_slice(&buffered, BacklogRequest::FromLastClear),
        &buffered[..]
    );
    assert!(backlog_slice(&[], BacklogRequest::FromLastClear).is_empty());
}

/// A cursor-home is not a clear.
#[test]
fn homing_the_cursor_is_not_treated_as_clearing_the_screen() {
    // `ESC[H` moves the cursor without erasing. A full-screen program that
    // homes and overwrites is ordinary, and treating it as a clear would
    // replay only the tail — painting a partial screen.
    let buffered = b"important context\x1b[Hoverwritten".to_vec();
    assert_eq!(
        backlog_slice(&buffered, BacklogRequest::FromLastClear),
        &buffered[..]
    );

    // `ESC[3J` — clear including scrollback — IS a clear.
    let wiped = b"gone\x1b[3Jkept".to_vec();
    assert_eq!(
        backlog_slice(&wiped, BacklogRequest::FromLastClear),
        b"\x1b[3Jkept"
    );
}

/// The most recent clear wins when there are several.
#[test]
fn the_latest_clear_wins() {
    // Two of the SAME sequence.
    let buffered = b"a\x1b[2Jb\x1b[2Jc".to_vec();
    // Replaying from the FIRST clear would paint content cleared long ago.
    assert_eq!(
        backlog_slice(&buffered, BacklogRequest::FromLastClear),
        b"\x1b[2Jc"
    );

    // And two DIFFERENT sequences, in both orders. This is the case the
    // same-sequence test above cannot reach: scanning finds the latest of each
    // kind independently, so picking the wrong one of those two is invisible
    // until a buffer contains both. A mutation taking the earlier survived
    // until this existed.
    let erase_then_scrollback = b"a\x1b[2Jb\x1b[3Jc".to_vec();
    assert_eq!(
        backlog_slice(&erase_then_scrollback, BacklogRequest::FromLastClear),
        b"\x1b[3Jc",
        "the later clear wins even when it is a different sequence"
    );

    let scrollback_then_erase = b"a\x1b[3Jb\x1b[2Jc".to_vec();
    assert_eq!(
        backlog_slice(&scrollback_then_erase, BacklogRequest::FromLastClear),
        b"\x1b[2Jc",
        "and in the other order"
    );
}

/// Output reaches every attachment, including read-only ones.
#[test]
fn output_fans_out_to_every_attachment() {
    let mut registry = AttachRegistry::new();
    let (writer, _) = registry.attach(AttachMode::ReadWrite, viewport(80, 24));
    let (viewer, _) = registry.attach(AttachMode::ReadOnly, viewport(100, 30));
    let (second_writer, _) = registry.attach(AttachMode::ReadWrite, viewport(90, 28));

    let targets = registry.output_targets();
    assert_eq!(targets.len(), 3);
    for id in [writer, viewer, second_writer] {
        assert!(
            targets.contains(&id),
            "every attachment receives output, including viewers"
        );
    }

    // Both writers may type: interleaved input into one PTY is the
    // collaboration feature, not a race to arbitrate away.
    let keystrokes = FollowerToServer::Keystrokes(b"x".to_vec());
    assert!(registry.admits(writer, &keystrokes));
    assert!(registry.admits(second_writer, &keystrokes));
    assert!(!registry.admits(viewer, &keystrokes));

    // Detaching one stops its output without disturbing the others — which is
    // what makes detach free.
    registry.detach(viewer);
    let targets = registry.output_targets();
    assert!(!targets.contains(&viewer));
    assert_eq!(targets.len(), 2);
}
